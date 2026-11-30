use super::super::command_arithmetic::Arithmetic;
use super::ssa::{Block, Definition, Instruction, Module};
use super::{Answer, Value};
use crate::value::Kind;
use std::collections::BTreeMap;

pub(in crate::ir) struct IntegerWords {
    pub constants: Vec<String>,
    pub operations: BTreeMap<usize, Arithmetic>,
}

// Keep the generated machine ABI at one word per scalar. Integer words index
// invocation-owned values, whereas Bool words still carry their values directly.
pub(in crate::ir) fn lower(module: &mut Module) -> Answer<()> {
    let mut state = IntegerWords {
        constants: vec!["0".into()],
        operations: BTreeMap::new(),
    };
    let mut constants = BTreeMap::from([(std::rc::Rc::new(0.into()), 0)]);
    for function in module.functions.values_mut() {
        for definition in &mut function.values {
            if let Some(Value::Int(number)) = &definition.constant {
                let index = *constants.entry(number.clone()).or_insert_with(|| {
                    let index = state.constants.len();
                    state.constants.push(number.to_string());
                    index
                });
                definition.constant = Some(Value::integer(index));
            }
        }
        replace(&mut function.body, &function.values, &mut state.operations)?;
    }
    module.integer_words = Some(state);
    Ok(())
}

fn replace(
    block: &mut Block,
    definitions: &[Definition],
    operations: &mut BTreeMap<usize, Arithmetic>,
) -> Answer<()> {
    for instruction in &mut block.code {
        match instruction {
            Instruction::Primitive(output, op, args) if definitions[args[0]].kind == Kind::Int => {
                let operation = Arithmetic::from_builtin(*op)
                    .ok_or("E_AOT_RANGE: unsupported integer command operation")?;
                let index = usize::MAX - 1 - operation as usize;
                operations.insert(index, operation);
                *instruction = Instruction::Call(vec![*output], index, std::mem::take(args));
            }
            Instruction::If { yes, no, .. } => {
                replace(yes, definitions, operations)?;
                replace(no, definitions, operations)?;
            }
            _ => {}
        }
    }
    Ok(())
}
