use super::{Answer, Builtin, Encoder, Value, numeric_tag, ssa, tail::argument_words, wide::Wide};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;

const PORTABLE_WASM_WORDS: usize = 1000;

pub(super) fn needs_frame(function: &Function) -> bool {
    function.parameters > PORTABLE_WASM_WORDS || function.returns.len() > PORTABLE_WASM_WORDS
}

pub(super) fn check_signature(symbol: usize, function: &Function) -> Answer<()> {
    if needs_frame(function) {
        return Err(format!(
            "E_AOT_WASM_SIGNATURE: function {symbol} has {} parameter words and {} result words; the direct Wasm limit is {PORTABLE_WASM_WORDS} per list",
            function.parameters,
            function.returns.len()
        ));
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) struct Frames<'a> {
    pub first_function: usize,
    pub push: usize,
    pub pop: usize,
    pub module: &'a ssa::Module,
}

pub(super) fn frame_bytes(words: usize) -> Answer<u32> {
    u32::try_from(words)
        .ok()
        .and_then(|words| words.checked_mul(8))
        .ok_or_else(|| "Wasm call frame is too large".into())
}

pub(super) fn emit(
    (symbol, function): (usize, &Function),
    functions: &BTreeMap<usize, usize>,
    runtime: &mut Option<Wide>,
    failure: Option<usize>,
    frames: Option<Frames<'_>>,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let slots = function.slots();
    // In the indirect convention the two parameters are pointers. Every
    // original SSA slot, including the parameters, becomes a Wasm local.
    let locals = if frames.is_some() {
        slots.count + 1
    } else {
        slots.count - function.parameters
    };
    let mut lowering = Lowering {
        function,
        symbol,
        functions,
        slots,
        runtime,
        failure,
        frames,
        uses_division: false,
    };
    let mut operations = Vec::new();
    if frames.is_some() {
        for index in 0..function.parameters {
            load(&mut operations, 0, index * 8);
            Operation::Set.encode(&mut operations, lowering.local(index));
        }
    }
    lowering.block(&mut operations, &function.body, None)?;
    let locals = (locals + if lowering.uses_division { 3 } else { 0 }) as u64;
    encoder.object(
        "a_wasm_function_body",
        &[&locals.to_le_bytes(), &operations],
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
    ReturnCall = 40,
    Load = 41,
    Store = 42,
    Wrap = 43,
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
    symbol: usize,
    functions: &'a BTreeMap<usize, usize>,
    slots: Slots,
    runtime: &'runtime mut Option<Wide>,
    failure: Option<usize>,
    frames: Option<Frames<'a>>,
    uses_division: bool,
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
                    self.call(code, *function, arguments, results)?;
                    if let Some(failure) = self.failure {
                        Operation::Call.encode(code, failure as i64);
                        Operation::If.encode(code, 0);
                        if self.frames.is_none() {
                            for _ in &self.function.returns {
                                Operation::Const.encode(code, 0);
                            }
                        }
                        Operation::Return.encode(code, 0);
                        Operation::End.encode(code, 0);
                    }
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
                if self.frames.is_some() {
                    self.store(code, 1, &value.ids)?;
                } else {
                    self.arguments(code, &value.ids)?;
                }
                Operation::Return.encode(code, 0);
            }
            Exit::Restart(function, arguments) => {
                let target = self.functions[function];
                if let Some(frames) = self.frames {
                    if target < frames.first_function {
                        return Err("cannot restart a Wasm command import".into());
                    }
                    let capacity =
                        argument_words(frames.module, self.symbol, self.function.parameters);
                    if arguments.len() > capacity {
                        return Err("Wasm tail call exceeds its input frame".into());
                    }
                    // The SSA arguments have already been loaded into locals.
                    self.store(code, 0, arguments)?;
                    Operation::Get.encode(code, 0);
                    Operation::Get.encode(code, 1);
                } else {
                    self.arguments(code, arguments)?;
                }
                Operation::ReturnCall.encode(code, target as i64);
            }
            Exit::Unreachable => Operation::Unreachable.encode(code, 0),
        }
        Ok(())
    }

    fn call(
        &mut self,
        code: &mut Vec<u8>,
        callee: usize,
        args: &[Id],
        results: &[Id],
    ) -> Answer<()> {
        let target = self.functions[&callee];
        let Some(frames) = self.frames.filter(|frames| target >= frames.first_function) else {
            self.arguments(code, args)?;
            Operation::Call.encode(code, target as i64);
            self.save(code, results);
            return Ok(());
        };

        let input_bytes = frame_bytes(argument_words(frames.module, callee, args.len()))?;
        let bytes = input_bytes
            .checked_add(frame_bytes(results.len())?)
            .ok_or("Wasm call frame is too large")?;
        let frame = (self.slots.count + 2) as i64;
        Operation::Const.encode(code, i64::from((bytes / 8).max(1)));
        Operation::Call.encode(code, frames.push as i64);
        Operation::Set.encode(code, frame);
        Operation::Get.encode(code, frame);
        record(code, numeric_tag(Builtin::Not), 0);
        Operation::If.encode(code, 0);
        Operation::Return.encode(code, 0);
        Operation::End.encode(code, 0);

        self.store(code, frame, args)?;
        Operation::Get.encode(code, frame);
        Operation::Get.encode(code, frame);
        Operation::Const.encode(code, i64::from(input_bytes));
        record(code, numeric_tag(Builtin::Add), 0);
        Operation::Call.encode(code, target as i64);
        for (index, &result) in results.iter().enumerate() {
            load(code, frame, input_bytes as usize + index * 8);
            Operation::Set.encode(code, self.local(result));
        }
        Operation::Get.encode(code, frame);
        Operation::Call.encode(code, frames.pop as i64);
        Ok(())
    }

    fn store(&mut self, code: &mut Vec<u8>, pointer: i64, values: &[Id]) -> Answer<()> {
        for (index, &value) in values.iter().enumerate() {
            Operation::Get.encode(code, pointer);
            Operation::Wrap.encode(code, 0);
            self.value(code, value)?;
            Operation::Store.encode(code, (index * 8) as i64);
        }
        Ok(())
    }

    fn primitive(&mut self, code: &mut Vec<u8>, builtin: Builtin) {
        let helper = match builtin {
            Builtin::Add => Some("add"),
            Builtin::Sub => Some("sub"),
            Builtin::Mul => Some("mul"),
            Builtin::Div | Builtin::Mod if self.runtime.is_none() => {
                self.uses_division = true;
                self.word_division(code, builtin);
                return;
            }
            Builtin::Div => Some("div"),
            Builtin::Mod => Some("mod"),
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

    fn word_division(&self, code: &mut Vec<u8>, builtin: Builtin) {
        let dividend = self.slots.count as i64 + if self.frames.is_some() { 3 } else { 0 };
        let divisor = dividend + 1;
        let remainder = dividend + 2;
        Operation::Set.encode(code, divisor);
        Operation::Set.encode(code, dividend);
        Operation::Get.encode(code, dividend);
        Operation::Get.encode(code, divisor);
        record(code, numeric_tag(Builtin::Mod), 0);
        Operation::Set.encode(code, remainder);

        let output = if builtin == Builtin::Div {
            Operation::Get.encode(code, dividend);
            Operation::Get.encode(code, divisor);
            record(code, numeric_tag(Builtin::Div), 0);
            Operation::Set.encode(code, dividend);
            dividend
        } else {
            remainder
        };
        Operation::Get.encode(code, remainder);
        Operation::Const.encode(code, 0);
        record(code, numeric_tag(Builtin::Less), 0);
        Operation::If.encode(code, 0);
        Operation::Get.encode(code, divisor);
        Operation::Const.encode(code, 0);
        record(code, numeric_tag(Builtin::Less), 0);
        Operation::If.encode(code, 0);
        for negative in [true, false] {
            Operation::Get.encode(code, output);
            if builtin == Builtin::Div {
                Operation::Const.encode(code, 1);
            } else {
                Operation::Get.encode(code, divisor);
            }
            let adjustment = if (builtin == Builtin::Div) == negative {
                Builtin::Add
            } else {
                Builtin::Sub
            };
            record(code, numeric_tag(adjustment), 0);
            Operation::Set.encode(code, output);
            if negative {
                Operation::Else.encode(code, 0);
            }
        }
        Operation::End.encode(code, 0);
        Operation::End.encode(code, 0);
        Operation::Get.encode(code, output);
    }

    fn save(&self, code: &mut Vec<u8>, outputs: &[Id]) {
        for &id in outputs.iter().rev() {
            Operation::Set.encode(code, self.local(id));
        }
    }

    fn local(&self, value: Id) -> i64 {
        self.slots.get(value) as i64 + if self.frames.is_some() { 2 } else { 0 }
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
            None => Operation::Get.encode(code, self.local(value)),
            _ => return Err("unsupported Wasm SSA value".into()),
        }
        Ok(())
    }
}

fn load(code: &mut Vec<u8>, pointer: i64, offset: usize) {
    Operation::Get.encode(code, pointer);
    Operation::Wrap.encode(code, 0);
    Operation::Load.encode(code, offset as i64);
}
