use super::{Answer, Value, sleb, ssa, uleb, wasm_scalar, wide::Wide};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;

pub(super) fn emit(
    function: &Function,
    functions: &BTreeMap<usize, usize>,
    runtime: &mut Option<Wide>,
) -> Answer<Vec<u8>> {
    let slots = function.slots();
    let locals = slots.count - function.parameters;
    let mut code = if locals == 0 {
        vec![0]
    } else {
        let mut declarations = vec![1];
        uleb(&mut declarations, locals);
        declarations.push(0x7e); // i64
        declarations
    };
    let mut lowering = Lowering {
        function,
        functions,
        slots,
        runtime,
    };
    lowering.block(&mut code, &function.body)?;
    code.push(0x0b); // end function
    Ok(code)
}

struct Lowering<'a, 'runtime> {
    function: &'a Function,
    functions: &'a BTreeMap<usize, usize>,
    slots: Slots,
    runtime: &'runtime mut Option<Wide>,
}

impl Lowering<'_, '_> {
    fn block(&mut self, code: &mut Vec<u8>, block: &Block) -> Answer<()> {
        for operation in &block.code {
            let result = match operation {
                Instruction::Primitive(result, primitive, arguments) => {
                    self.arguments(code, arguments)?;
                    if let Some(runtime) = &self.runtime {
                        runtime.operation(code, *primitive);
                    } else {
                        wasm_scalar(code, *primitive);
                    }
                    Some(*result)
                }
                Instruction::Call(result, function, arguments) => {
                    self.arguments(code, arguments)?;
                    code.push(0x10); // call
                    uleb(code, self.functions[function]);
                    Some(*result)
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.value(code, *condition)?;
                    code.push(0xa7); // i32.wrap_i64 (Bool immediate)
                    code.extend([0x04, if result.is_some() { 0x7e } else { 0x40 }]);
                    self.block(code, yes)?;
                    code.push(0x05); // else
                    self.block(code, no)?;
                    code.push(0x0b); // end if
                    *result
                }
            };
            if let Some(result) = result {
                code.push(0x21); // local.set
                uleb(code, self.slots.get(result));
            }
        }
        match block.exit {
            Exit::Continue => {}
            Exit::Yield(value) => self.value(code, value)?,
            Exit::Return(value) => {
                self.value(code, value)?;
                code.push(0x0f); // return
            }
            Exit::Unreachable => code.push(0x00), // unreachable after two returning arms
        }
        Ok(())
    }

    fn arguments(&mut self, code: &mut Vec<u8>, arguments: &[Id]) -> Answer<()> {
        for value in arguments {
            self.value(code, *value)?;
        }
        Ok(())
    }

    fn value(&mut self, code: &mut Vec<u8>, value: Id) -> Answer<()> {
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => code.extend([0x42, u8::from(*value)]),
            Some(Value::Int(value)) => {
                let value = if let Some(runtime) = &mut self.runtime {
                    runtime.constant(value)?
                } else {
                    i64::try_from(value.as_ref())
                        .map_err(|_| "narrow SSA constant exceeds signed 64-bit range")?
                };
                code.push(0x42); // i64.const
                sleb(code, value);
            }
            None => {
                code.push(0x20); // local.get
                uleb(code, self.slots.get(value));
            }
            _ => return Err("unsupported Wasm SSA value".into()),
        }
        Ok(())
    }
}
