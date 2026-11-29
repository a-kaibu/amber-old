use super::{Answer, Program, Value, Width, ssa};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;
use std::ops::Range;

pub(super) fn emit(
    module: &ssa::Module,
    startup: &[u8],
    width: Width,
    compiler: &Program,
) -> Answer<Vec<u8>> {
    let mut code = Encoding::default();
    let mut calls = vec![(code.push(Operation::Call), module.entry)];
    let mut jumps = Vec::new();
    let mut labels = BTreeMap::new();
    for (&index, function) in &module.functions {
        labels.insert(index, code.index());
        let slots = function.slots();
        code.push(Operation::Frame);
        reserve_frame(&mut code, slots.count * width.bytes());
        for local in 0..function.parameters {
            let offset = (16 + (function.parameters - 1 - local) * width.bytes()) as i32;
            access(&mut code, Operation::ReadFrame, 0, offset);
            if width == Width::Double {
                access(&mut code, Operation::ReadFrame, 2, offset + 8);
            }
            store(&mut code, slots.get(local), width);
        }
        let mut lowering = Lowering {
            code: &mut code,
            calls: &mut calls,
            jumps: &mut jumps,
            function,
            slots,
            width,
        };
        lowering.block(&function.body, None)?;
    }
    let (mut bytes, regions) = code.finish(compiler, startup)?;
    for (site, target) in calls
        .into_iter()
        .map(|(site, target)| (site, labels[&target]))
        .chain(jumps)
    {
        let offset = regions[site].end - 4;
        let label = regions
            .get(target)
            .map_or(bytes.len(), |region| region.start);
        relocate(&mut bytes, offset, label)?;
    }
    Ok(bytes)
}

// These are transport tags for compiler/backend/x86.amber.
#[repr(u8)]
#[derive(Clone, Copy)]
enum Operation {
    Call,
    Jump,
    IfFalse,
    Frame,
    Leave,
    Trap,
    PushLow,
    PushHigh,
    Probe,
    StackReserve,
    StackFree,
    ReadFrame,
    WriteFrame,
    ReadStack,
    Immediate,
    Primitive,
}

#[derive(Default)]
struct Encoding(Vec<u8>);

impl Encoding {
    fn index(&self) -> usize {
        self.0.len() / 10
    }

    fn push(&mut self, operation: Operation) -> usize {
        let index = self.index();
        self.operand(operation, 0, 0);
        index
    }

    fn operand(&mut self, operation: Operation, register: u8, value: u64) {
        self.0.extend([operation as u8, register]);
        self.0.extend(value.to_le_bytes());
    }

    fn finish(self, compiler: &Program, startup: &[u8]) -> Answer<(Vec<u8>, Vec<Range<usize>>)> {
        let encoded =
            compiler.text_entry("a_encode_x86_operations", &[&self.0], &mut crate::no_solver)?;
        let mut remaining = encoded.as_slice();
        let mut bytes = Vec::new();
        let mut regions = Vec::with_capacity(self.index());
        for index in 0..self.index() {
            let (&length, code) = remaining
                .split_first()
                .ok_or("incomplete x86-64 encoding")?;
            let (operation, rest) = code
                .split_at_checked(length.into())
                .ok_or("truncated x86-64 instruction")?;
            let start = bytes.len();
            bytes.extend_from_slice(operation);
            regions.push(start..bytes.len());
            if index == 0 {
                bytes.extend_from_slice(startup);
            }
            remaining = rest;
        }
        if !remaining.is_empty() {
            return Err("unexpected bytes after x86-64 encoding".into());
        }
        Ok((bytes, regions))
    }
}

struct Lowering<'a> {
    code: &'a mut Encoding,
    calls: &'a mut Vec<(usize, usize)>,
    jumps: &'a mut Vec<(usize, usize)>,
    function: &'a Function,
    slots: Slots,
    width: Width,
}

impl Lowering<'_> {
    fn block(&mut self, block: &Block, outputs: Option<&[Id]>) -> Answer<()> {
        for operation in &block.code {
            match operation {
                Instruction::Primitive(result, primitive, arguments) => {
                    for (register, value) in arguments.iter().enumerate() {
                        self.value(*value, register as u8)?;
                    }
                    self.code.operand(
                        Operation::Primitive,
                        super::numeric_tag(*primitive),
                        u64::from(self.width == Width::Double),
                    );
                    store(self.code, self.slots.get(*result), self.width);
                }
                Instruction::Call(results, function, arguments) => {
                    if results.len() > 1 {
                        reserve_frame(self.code, results.len() * self.width.bytes());
                    }
                    for value in arguments {
                        self.value(*value, 0)?;
                        if self.width == Width::Double {
                            self.code.push(Operation::PushHigh);
                        }
                        self.code.push(Operation::PushLow);
                    }
                    self.calls
                        .push((self.code.push(Operation::Call), *function));
                    stack_adjust(
                        self.code,
                        Operation::StackFree,
                        arguments.len() * self.width.bytes(),
                    );
                    self.receive(results);
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.value(*condition, 0)?;
                    let alternate = self.code.push(Operation::IfFalse);
                    self.block(yes, result.as_deref())?;
                    let join = matches!(yes.exit, Exit::Continue | Exit::Yield(_))
                        .then(|| self.code.push(Operation::Jump));
                    self.jumps.push((alternate, self.code.index()));
                    self.block(no, result.as_deref())?;
                    if let Some(join) = join {
                        self.jumps.push((join, self.code.index()));
                    }
                }
            }
        }
        match &block.exit {
            Exit::Continue => {}
            Exit::Yield(value) => {
                let outputs = outputs.ok_or("unexpected SSA yield")?;
                for (&input, &output) in value.ids.iter().zip(outputs) {
                    self.value(input, 0)?;
                    store(self.code, self.slots.get(output), self.width);
                }
            }
            Exit::Return(value) => {
                match value.ids.as_slice() {
                    [id] => self.value(*id, 0)?,
                    fields => {
                        for (index, &field) in fields.iter().enumerate() {
                            self.value(field, 0)?;
                            // The caller reserves the result area above the argument block.
                            let offset = (16
                                + (self.function.parameters + index) * self.width.bytes())
                                as i32;
                            access(self.code, Operation::WriteFrame, 0, offset);
                            if self.width == Width::Double {
                                access(self.code, Operation::WriteFrame, 2, offset + 8);
                            }
                        }
                    }
                }
                self.code.push(Operation::Leave);
            }
            Exit::Unreachable => {
                self.code.push(Operation::Trap);
            }
        }
        Ok(())
    }

    fn receive(&mut self, results: &[Id]) {
        match results {
            [result] => store(self.code, self.slots.get(*result), self.width),
            fields => {
                let bytes = self.width.bytes();
                for (index, &result) in fields.iter().enumerate() {
                    let offset = (index * bytes) as i32;
                    access(self.code, Operation::ReadStack, 0, offset);
                    if self.width == Width::Double {
                        access(self.code, Operation::ReadStack, 2, offset + 8);
                    }
                    store(self.code, self.slots.get(result), self.width);
                }
                stack_adjust(self.code, Operation::StackFree, fields.len() * bytes);
            }
        }
    }

    fn value(&mut self, value: Id, operand: u8) -> Answer<()> {
        let high = if operand == 0 { 2 } else { 8 }; // rdx or r8
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => {
                self.code
                    .operand(Operation::Immediate, operand, u64::from(*value));
                if self.width == Width::Double {
                    self.code.operand(Operation::Immediate, high, 0);
                }
            }
            Some(Value::Int(value)) => {
                let value = i128::try_from(value.as_ref())
                    .map_err(|_| "x86-64 SSA constant exceeds the native arithmetic width")?;
                self.code
                    .operand(Operation::Immediate, operand, value as u64);
                if self.width == Width::Double {
                    self.code
                        .operand(Operation::Immediate, high, (value >> 64) as u64);
                }
            }
            None => {
                let offset = local_disp(self.slots.get(value), self.width);
                access(self.code, Operation::ReadFrame, operand, offset);
                if self.width == Width::Double {
                    access(self.code, Operation::ReadFrame, high, offset + 8);
                }
            }
            _ => return Err("unsupported x86-64 SSA value".into()),
        }
        Ok(())
    }
}

fn reserve_frame(code: &mut Encoding, mut bytes: usize) {
    const PAGE: usize = 4096;
    while bytes >= PAGE {
        stack_adjust(code, Operation::StackReserve, PAGE);
        code.push(Operation::Probe);
        bytes -= PAGE;
    }
    stack_adjust(code, Operation::StackReserve, bytes);
}

fn stack_adjust(code: &mut Encoding, operation: Operation, bytes: usize) {
    if bytes != 0 {
        code.operand(operation, 0, bytes as u64);
    }
}

fn local_disp(slot: usize, width: Width) -> i32 {
    -(((slot + 1) * width.bytes()) as i32)
}

fn store(code: &mut Encoding, slot: usize, width: Width) {
    let offset = local_disp(slot, width);
    access(code, Operation::WriteFrame, 0, offset);
    if width == Width::Double {
        access(code, Operation::WriteFrame, 2, offset + 8);
    }
}

fn access(code: &mut Encoding, operation: Operation, register: u8, offset: i32) {
    code.operand(operation, register, offset as i64 as u64);
}

fn relocate(code: &mut [u8], offset: usize, label: usize) -> Answer<()> {
    let relative = i32::try_from(label as i64 - (offset as i64 + 4))
        .map_err(|_| "x86-64 branch is out of range")?;
    code[offset..offset + 4].copy_from_slice(&relative.to_le_bytes());
    Ok(())
}
