use super::super::command_arithmetic::Arithmetic;
use super::super::command_text::Operation;
use super::ssa::{Block, Definition, Instruction, Module};
use super::tail;
use super::{Answer, Value};
use crate::value::Kind;
use std::collections::BTreeMap;
use std::rc::Rc;

pub(in crate::ir) struct IntegerWords {
    pub constants: Vec<String>,
    pub text: Vec<Vec<u8>>,
    pub operations: BTreeMap<usize, (i32, usize)>,
    pub(super) tail_groups: BTreeMap<usize, usize>,
    pub(super) argument_capacities: BTreeMap<usize, usize>,
}

// Int and byte words index invocation-owned values. Bool words carry their value.
pub(in crate::ir) fn lower(module: &mut Module, managed: bool) -> Answer<()> {
    let tail_groups = if managed {
        tail::groups(module)
    } else {
        BTreeMap::new()
    };
    let mut state = IntegerWords {
        constants: vec!["0".into()],
        text: vec![Vec::new()],
        operations: BTreeMap::new(),
        argument_capacities: tail::argument_capacities(module, &tail_groups),
        tail_groups,
    };
    let mut integers = BTreeMap::from([(Rc::new(0.into()), 0)]);
    let mut texts = BTreeMap::from([(Rc::<[u8]>::from([]), 0)]);
    for (&index, function) in &mut module.functions {
        for definition in &mut function.values {
            let index = match &definition.constant {
                Some(Value::Int(number)) => *integers.entry(number.clone()).or_insert_with(|| {
                    let index = state.constants.len();
                    state.constants.push(number.to_string());
                    index
                }),
                Some(Value::Text(bytes)) => *texts.entry(bytes.clone()).or_insert_with(|| {
                    let index = state.text.len();
                    state.text.push(bytes.to_vec());
                    index
                }),
                _ => continue,
            };
            definition.constant = Some(Value::integer(index));
        }
        replace(
            &mut function.body,
            &mut function.values,
            &mut state,
            &module.imports,
            managed.then_some(index),
            false,
        )?;
    }
    module.integer_words = Some(state);
    Ok(())
}

fn replace(
    block: &mut Block,
    definitions: &mut Vec<Definition>,
    state: &mut IntegerWords,
    imports: &BTreeMap<usize, crate::ir::CommandImport>,
    owner: Option<usize>,
    returned_yield: bool,
) -> Answer<()> {
    let source = std::mem::take(&mut block.code);
    let count = source.len();
    for (index, mut instruction) in source.into_iter().enumerate() {
        let returned = tail::returned_ids(block, index + 1 == count, returned_yield);
        match &mut instruction {
            Instruction::Primitive(output, builtin, args) => {
                let first = definitions[args[0]].kind;
                let operation = if owner.is_some()
                    && let Some(op) = Operation::from_builtin(*builtin, first)
                {
                    Some((op as i32, op.arity()))
                } else if first == Kind::Int {
                    let op = Arithmetic::from_builtin(*builtin)
                        .ok_or("E_AOT_RANGE: unsupported integer command operation")?;
                    Some((op.opcode(), op.arity()))
                } else {
                    None
                };
                if let Some((opcode, arity)) = operation {
                    let index = state.target(opcode, arity);
                    instruction = Instruction::Call(vec![*output], index, std::mem::take(args));
                }
            }
            Instruction::Call(results, callee, arguments)
                if owner.is_some() && !imports.contains_key(callee) =>
            {
                if returned == Some(results.as_slice())
                    && owner.and_then(|caller| state.tail_groups.get(&caller))
                        == state.tail_groups.get(callee)
                {
                    for &argument in arguments.iter() {
                        let op = match definitions[argument].kind {
                            Kind::Int => Operation::RetainInteger,
                            Kind::Text => Operation::RetainText,
                            _ => continue,
                        };
                        state.scope(&mut block.code, definitions, op, vec![argument]);
                    }
                    state.scope(&mut block.code, definitions, Operation::Restart, Vec::new());
                    block.exit = super::ssa::Exit::Restart(*callee, std::mem::take(arguments));
                    continue;
                }
                let keep = results
                    .iter()
                    .filter_map(|&result| match definitions[result].kind {
                        Kind::Int => Some((Operation::KeepInteger, result)),
                        Kind::Text => Some((Operation::KeepText, result)),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                state.scope(&mut block.code, definitions, Operation::Enter, Vec::new());
                block.code.push(instruction);
                for (op, result) in keep {
                    state.scope(&mut block.code, definitions, op, vec![result]);
                }
                state.scope(&mut block.code, definitions, Operation::Leave, Vec::new());
                continue;
            }
            Instruction::If {
                yes, no, result, ..
            } => {
                let returned_yield = returned.is_some() && returned == result.as_deref();
                replace(yes, definitions, state, imports, owner, returned_yield)?;
                replace(no, definitions, state, imports, owner, returned_yield)?;
            }
            _ => {}
        }
        block.code.push(instruction);
    }
    Ok(())
}

impl IntegerWords {
    fn target(&mut self, opcode: i32, arity: usize) -> usize {
        let id = usize::MAX - 1 - opcode as usize; // usize::MAX is the failure trampoline.
        self.operations.insert(id, (opcode, arity));
        id
    }

    fn scope(
        &mut self,
        code: &mut Vec<Instruction>,
        definitions: &mut Vec<Definition>,
        operation: Operation,
        arguments: Vec<usize>,
    ) {
        let result = definitions.len();
        definitions.push(Definition {
            kind: Kind::Bool,
            constant: None,
        });
        let target = self.target(operation as i32, operation.arity());
        code.push(Instruction::Call(vec![result], target, arguments));
    }
}
