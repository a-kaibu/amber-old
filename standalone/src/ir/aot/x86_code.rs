use super::{
    Answer, Encoder, FAILURE_IMPORT, Value, Width,
    operations::Operations,
    relocations, ssa,
    tail::{NativeFrames, argument_words},
};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;

pub(super) fn emit(
    module: &ssa::Module,
    startup: &[u8],
    width: Width,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    emit_entry(
        module,
        Vec::new(),
        startup,
        &BTreeMap::new(),
        width,
        encoder,
    )
}

pub(super) fn emit_entry(
    module: &ssa::Module,
    prefix: Vec<u8>,
    startup: &[u8],
    imports: &BTreeMap<usize, usize>,
    width: Width,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let mut code = Encoding::default();
    let mut calls = vec![(code.push(Operation::Call), module.entry)];
    let mut jumps = Vec::new();
    let mut labels = BTreeMap::new();
    let mut restart_labels = BTreeMap::new();
    let mut restarts = Vec::new();
    let frames = NativeFrames::new(module);
    for (&index, function) in &module.functions {
        labels.insert(index, code.index());
        let slots = &frames.slots[&index];
        let argument_capacity = argument_words(module, index, function.parameters);
        code.push(Operation::Frame);
        reserve_frame(&mut code, frames.capacity(index) * width.bytes());
        for local in 0..function.parameters {
            let offset = (16 + (argument_capacity - 1 - local) * width.bytes()) as i32;
            access(&mut code, Operation::ReadFrame, 0, offset);
            if width == Width::Double {
                access(&mut code, Operation::ReadFrame, 2, offset + 8);
            }
            store(&mut code, slots.get(local), width);
        }
        restart_labels.insert(index, code.index());
        let mut lowering = Lowering {
            code: &mut code,
            calls: &mut calls,
            jumps: &mut jumps,
            restarts: &mut restarts,
            frames: &frames,
            function,
            module,
            argument_capacity,
            slots,
            width,
            check_failure: imports.contains_key(&FAILURE_IMPORT),
        };
        lowering.block(&function.body, None)?;
    }
    jumps.extend(
        restarts
            .into_iter()
            .map(|(site, callee)| (site, restart_labels[&callee])),
    );
    let (mut bytes, regions) = code.finish(
        encoder,
        "a_encode_x86_operations",
        prefix,
        startup,
        labels.values().copied(),
    )?;
    let mut sites = calls
        .into_iter()
        .map(|(site, callee)| {
            let target = if let Some(label) = labels.get(&callee) {
                regions[*label].start
            } else {
                *imports.get(&callee).ok_or("missing x86 runtime import")?
            };
            Ok(relocations::Relocation {
                offset: regions[site].end - 4,
                target,
                conditional: false,
            })
        })
        .collect::<Answer<Vec<_>>>()?;
    sites.extend(jumps.into_iter().map(|(site, target)| {
        relocations::Relocation {
            offset: regions[site].end - 4,
            target: regions
                .get(target)
                .map_or(bytes.len(), |region| region.start),
            conditional: false,
        }
    }));
    relocations::apply(&mut bytes, sites, relocate)?;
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

type Encoding = Operations<2>;

impl Encoding {
    fn push(&mut self, operation: Operation) -> usize {
        self.write([operation as u8, 0], 0)
    }

    fn operand(&mut self, operation: Operation, register: u8, value: u64) {
        self.write([operation as u8, register], value);
    }
}

struct Lowering<'a> {
    code: &'a mut Encoding,
    calls: &'a mut Vec<(usize, usize)>,
    jumps: &'a mut Vec<(usize, usize)>,
    restarts: &'a mut Vec<(usize, usize)>,
    function: &'a Function,
    module: &'a ssa::Module,
    argument_capacity: usize,
    slots: &'a Slots,
    frames: &'a NativeFrames,
    width: Width,
    check_failure: bool,
}

impl Lowering<'_> {
    fn block(&mut self, block: &Block, outputs: Option<&[Id]>) -> Answer<()> {
        for operation in &block.code {
            match operation {
                Instruction::Primitive(result, primitive, arguments) => {
                    if self.width != Width::Word
                        && matches!(primitive, super::Builtin::Div | super::Builtin::Mod)
                    {
                        return Err("wide x86-64 division requires the Amber runtime".into());
                    }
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
                    let capacity = argument_words(self.module, *function, arguments.len());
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
                    reserve_frame(self.code, (capacity - arguments.len()) * self.width.bytes());
                    self.calls
                        .push((self.code.push(Operation::Call), *function));
                    stack_adjust(
                        self.code,
                        Operation::StackFree,
                        capacity * self.width.bytes(),
                    );
                    self.receive(results);
                    if self.check_failure {
                        self.check_call_failure();
                    }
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
                            let offset =
                                (16 + (self.argument_capacity + index) * self.width.bytes()) as i32;
                            access(self.code, Operation::WriteFrame, 0, offset);
                            if self.width == Width::Double {
                                access(self.code, Operation::WriteFrame, 2, offset + 8);
                            }
                        }
                    }
                }
                self.code.push(Operation::Leave);
            }
            Exit::Restart(callee, arguments) => {
                // Snapshot the arguments first because their source slots can
                // overlap the parameter slots overwritten for the next turn.
                for &argument in arguments {
                    self.value(argument, 0)?;
                    self.code.push(Operation::PushLow);
                }
                let target = &self.frames.slots[callee];
                for index in 0..arguments.len() {
                    let offset = ((arguments.len() - 1 - index) * 8) as i32;
                    access(self.code, Operation::ReadStack, 0, offset);
                    store(self.code, target.get(index), Width::Word);
                }
                stack_adjust(self.code, Operation::StackFree, arguments.len() * 8);
                self.restarts
                    .push((self.code.push(Operation::Jump), *callee));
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

    fn check_call_failure(&mut self) {
        self.calls
            .push((self.code.push(Operation::Call), FAILURE_IMPORT));
        let okay = self.code.push(Operation::IfFalse);
        let words = self.function.returns.len();
        self.code.operand(Operation::Immediate, 0, 0);
        if words > 1 {
            for index in 0..words {
                let offset = (16 + (self.argument_capacity + index) * self.width.bytes()) as i32;
                access(self.code, Operation::WriteFrame, 0, offset);
            }
        }
        self.code.push(Operation::Leave);
        self.jumps.push((okay, self.code.index()));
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

fn relocate(field: &mut [u8], site: relocations::Relocation) -> Answer<()> {
    let relative = i32::try_from(site.target as i64 - (site.offset as i64 + 4))
        .map_err(|_| "x86-64 branch is out of range")?;
    field.copy_from_slice(&relative.to_le_bytes());
    Ok(())
}
