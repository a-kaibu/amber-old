use super::{Answer, Builtin, Program, Value, numeric_tag, ssa, wide::Wide};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;

pub(super) fn emit(
    function: &Function,
    functions: &BTreeMap<usize, usize>,
    runtime: &mut Option<Wide>,
    compiler: &Program,
) -> Answer<Vec<u8>> {
    let slots = function.slots();
    let locals = (slots.count - function.parameters) as u64;
    let mut lowering = Lowering {
        function,
        functions,
        slots,
        runtime,
    };
    let mut operations = Vec::new();
    lowering.block(&mut operations, &function.body, None)?;
    compiler.text_entry(
        "a_wasm_function_body",
        &[&locals.to_le_bytes(), &operations],
        &mut crate::no_solver,
    )
}

// These are transport tags for compiler/backend/wasm.amber.
#[repr(u8)]
enum Operation {
    Const = 1,
    Get,
    Set,
    Call,
    If,
    Else,
    End,
    Return,
    Unreachable,
}

impl Operation {
    fn encode(self, operations: &mut Vec<u8>, operand: i64) {
        record(operations, self as u8, operand);
    }
}

fn record(operations: &mut Vec<u8>, tag: u8, operand: i64) {
    operations.push(tag);
    operations.extend(operand.to_le_bytes());
}

struct Lowering<'a, 'runtime> {
    function: &'a Function,
    functions: &'a BTreeMap<usize, usize>,
    slots: Slots,
    runtime: &'runtime mut Option<Wide>,
}

impl Lowering<'_, '_> {
    fn block(&mut self, code: &mut Vec<u8>, block: &Block, outputs: Option<&[Id]>) -> Answer<()> {
        for operation in &block.code {
            match operation {
                Instruction::Primitive(result, primitive, arguments) => {
                    self.arguments(code, arguments)?;
                    self.primitive(code, *primitive);
                    self.save(code, &[*result]);
                }
                Instruction::Call(results, function, arguments) => {
                    self.arguments(code, arguments)?;
                    Operation::Call.encode(code, self.functions[function] as i64);
                    self.save(code, results);
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.value(code, *condition)?;
                    Operation::If.encode(code, 0);
                    self.block(code, yes, result.as_deref())?;
                    Operation::Else.encode(code, 0);
                    self.block(code, no, result.as_deref())?;
                    Operation::End.encode(code, 0);
                }
            }
        }
        match &block.exit {
            Exit::Continue => {}
            Exit::Yield(value) => {
                self.arguments(code, &value.ids)?;
                self.save(code, outputs.ok_or("unexpected SSA yield")?);
            }
            Exit::Return(value) => {
                self.arguments(code, &value.ids)?;
                Operation::Return.encode(code, 0);
            }
            Exit::Unreachable => Operation::Unreachable.encode(code, 0),
        }
        Ok(())
    }

    fn primitive(&self, code: &mut Vec<u8>, builtin: Builtin) {
        let helper = match builtin {
            Builtin::Add => Some("add"),
            Builtin::Sub => Some("sub"),
            Builtin::Mul => Some("mul"),
            Builtin::Neg => Some("neg"),
            Builtin::Not => None,
            Builtin::Equal | Builtin::IntEqual | Builtin::Different => Some("equal"),
            Builtin::Less | Builtin::LessEqual | Builtin::Greater | Builtin::GreaterEqual => {
                Some("compare")
            }
            _ => unreachable!("validated Wasm numeric operation"),
        };
        let index = self
            .runtime
            .as_ref()
            .zip(helper)
            .map_or(0, |(runtime, name)| runtime.helper_index(name) as i64 + 1);
        record(code, numeric_tag(builtin), index);
    }

    fn save(&self, code: &mut Vec<u8>, outputs: &[Id]) {
        for &id in outputs.iter().rev() {
            Operation::Set.encode(code, self.slots.get(id) as i64);
        }
    }

    fn arguments(&mut self, code: &mut Vec<u8>, arguments: &[Id]) -> Answer<()> {
        for value in arguments {
            self.value(code, *value)?;
        }
        Ok(())
    }

    fn value(&mut self, code: &mut Vec<u8>, value: Id) -> Answer<()> {
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => Operation::Const.encode(code, i64::from(*value)),
            Some(Value::Int(value)) => {
                let value = if let Some(runtime) = &mut self.runtime {
                    runtime.constant(value)?
                } else {
                    i64::try_from(value.as_ref())
                        .map_err(|_| "narrow SSA constant exceeds signed 64-bit range")?
                };
                Operation::Const.encode(code, value);
            }
            None => Operation::Get.encode(code, self.slots.get(value) as i64),
            _ => return Err("unsupported Wasm SSA value".into()),
        }
        Ok(())
    }
}
