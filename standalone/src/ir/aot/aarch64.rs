use super::{
    Answer, Encoder, FAILURE_IMPORT, Value, Width, link_elf,
    operations::Operations,
    relocations, ssa,
    tail::{NativeFrames, argument_words},
};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;

const FRAME: u8 = 29;
const STACK: u8 = 31;
const SCRATCH: u8 = 9;

pub(in crate::ir) fn elf(
    module: &ssa::Module,
    width: Width,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let startup = [
        0xd2800021, // mov x1, #1
        0xca010000, // eor x0, x0, x1
        0xd2800ba8, // mov x8, #93 (SYS_exit)
        0xd4000001, // svc #0
    ];
    let code = machine_code(module, &[], &startup, width, encoder)?;
    link_elf(encoder.compiler, &code, b"aarch64")
}

pub(super) fn machine_code(
    module: &ssa::Module,
    prologue: &[u32],
    startup: &[u32],
    width: Width,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    emit_entry(module, prologue, startup, &BTreeMap::new(), width, encoder)
}

pub(super) fn emit_entry(
    module: &ssa::Module,
    prologue: &[u32],
    startup: &[u32],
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
        let params = function.parameters;
        let argument_capacity = argument_words(module, index, params);
        code.push(Operation::Frame);
        reserve_frame(&mut code, frames.capacity(index));
        for local in 0..params {
            adjust(
                &mut code,
                SCRATCH,
                FRAME,
                (16 + (argument_capacity - 1 - local) * 16) as i32,
            );
            load_pair(&mut code, 0, width);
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
            .map(|(site, callee)| (site, restart_labels[&callee], false)),
    );
    let prologue = prologue
        .iter()
        .copied()
        .flat_map(u32::to_le_bytes)
        .collect();
    let startup: Vec<_> = startup.iter().copied().flat_map(u32::to_le_bytes).collect();
    let (mut bytes, regions) = code.finish(
        encoder,
        "a_encode_arm_operations",
        prologue,
        &startup,
        labels.values().copied(),
    )?;
    let mut sites = calls
        .into_iter()
        .map(|(site, callee)| {
            let target = if let Some(label) = labels.get(&callee) {
                regions[*label].start
            } else {
                *imports.get(&callee).ok_or("missing ARM64 runtime import")?
            };
            Ok(relocations::Relocation {
                offset: regions[site].start,
                target,
                conditional: false,
            })
        })
        .collect::<Answer<Vec<_>>>()?;
    sites.extend(jumps.into_iter().map(|(site, target, conditional)| {
        relocations::Relocation {
            offset: regions[site].start,
            target: regions
                .get(target)
                .map_or(bytes.len(), |region| region.start),
            conditional,
        }
    }));
    relocations::apply(&mut bytes, sites, relocate)?;
    Ok(bytes)
}

// These are transport tags for compiler/backend/arm64.amber.
#[repr(u8)]
#[derive(Clone, Copy)]
enum Operation {
    Call,
    Jump,
    IfFalse,
    Frame,
    Leave,
    Trap,
    Probe,
    PushArg,
    Adjust,
    Load,
    Store,
    Immediate,
    Primitive,
}

type Encoding = Operations<3>;

impl Encoding {
    fn push(&mut self, operation: Operation) -> usize {
        self.write([operation as u8, 0, 0], 0)
    }

    fn operand(&mut self, operation: Operation, first: u8, second: u8, operand: u64) {
        self.write([operation as u8, first, second], operand);
    }
}

struct Lowering<'a> {
    code: &'a mut Encoding,
    calls: &'a mut Vec<(usize, usize)>,
    jumps: &'a mut Vec<(usize, usize, bool)>,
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
                        return Err("wide AArch64 division requires the Amber runtime".into());
                    }
                    for (register, value) in arguments.iter().enumerate() {
                        self.value(*value, register as u8)?;
                    }
                    self.code.operand(
                        Operation::Primitive,
                        super::numeric_tag(*primitive),
                        wide(self.width),
                        0,
                    );
                    store(self.code, self.slots.get(*result), self.width);
                }
                Instruction::Call(results, function, arguments) => {
                    let capacity = argument_words(self.module, *function, arguments.len());
                    if results.len() > 1 {
                        reserve_frame(self.code, results.len());
                    }
                    for value in arguments {
                        self.value(*value, 0)?;
                        self.code
                            .operand(Operation::PushArg, wide(self.width), 0, 0);
                    }
                    reserve_frame(self.code, capacity - arguments.len());
                    self.calls
                        .push((self.code.push(Operation::Call), *function));
                    adjust(self.code, STACK, STACK, capacity as i32 * 16);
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
                    self.jumps.push((alternate, self.code.index(), true));
                    self.block(no, result.as_deref())?;
                    if let Some(join) = join {
                        self.jumps.push((join, self.code.index(), false));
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
                            let offset = (16 + (self.argument_capacity + index) * 16) as i32;
                            adjust(self.code, SCRATCH, FRAME, offset);
                            store_pair(self.code, self.width);
                        }
                    }
                }
                self.code.push(Operation::Leave);
            }
            Exit::Restart(callee, arguments) => {
                // Preserve the values first when parameter and source slots overlap.
                for &argument in arguments {
                    self.value(argument, 0)?;
                    self.code.operand(Operation::PushArg, 0, 0, 0);
                }
                let target = &self.frames.slots[callee];
                for index in 0..arguments.len() {
                    adjust(
                        self.code,
                        SCRATCH,
                        STACK,
                        ((arguments.len() - 1 - index) * 16) as i32,
                    );
                    load_pair(self.code, 0, Width::Word);
                    store(self.code, target.get(index), Width::Word);
                }
                adjust(self.code, STACK, STACK, (arguments.len() * 16) as i32);
                self.restarts
                    .push((self.code.push(Operation::Jump), *callee));
            }
            Exit::Unreachable => {
                self.code.push(Operation::Trap);
            }
        }
        Ok(())
    }

    fn check_call_failure(&mut self) {
        self.calls
            .push((self.code.push(Operation::Call), FAILURE_IMPORT));
        let success = self.code.push(Operation::IfFalse);
        self.code.operand(Operation::Immediate, 0, 0, 0);
        let words = self.function.returns.len();
        if words > 1 {
            for index in 0..words {
                let offset = (16 + (self.argument_capacity + index) * 16) as i32;
                adjust(self.code, SCRATCH, FRAME, offset);
                store_pair(self.code, Width::Word);
            }
        }
        self.code.push(Operation::Leave);
        self.jumps.push((success, self.code.index(), true));
    }

    fn receive(&mut self, results: &[Id]) {
        match results {
            [result] => store(self.code, self.slots.get(*result), self.width),
            fields => {
                for (index, &result) in fields.iter().enumerate() {
                    adjust(self.code, SCRATCH, STACK, (index * 16) as i32);
                    load_pair(self.code, 0, self.width);
                    store(self.code, self.slots.get(result), self.width);
                }
                adjust(self.code, STACK, STACK, (fields.len() * 16) as i32);
            }
        }
    }

    fn value(&mut self, value: Id, operand: u8) -> Answer<()> {
        let register = if self.width == Width::Double {
            operand * 2
        } else {
            operand
        };
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => {
                self.code
                    .operand(Operation::Immediate, register, 0, u64::from(*value));
                if self.width == Width::Double {
                    self.code.operand(Operation::Immediate, register + 1, 0, 0);
                }
            }
            Some(Value::Int(value)) => {
                let value = i128::try_from(value.as_ref())
                    .map_err(|_| "AArch64 SSA constant exceeds the native arithmetic width")?;
                self.code
                    .operand(Operation::Immediate, register, 0, value as u64);
                if self.width == Width::Double {
                    self.code
                        .operand(Operation::Immediate, register + 1, 0, (value >> 64) as u64);
                }
            }
            None => {
                adjust(
                    self.code,
                    SCRATCH,
                    FRAME,
                    local_offset(self.slots.get(value)),
                );
                load_pair(self.code, register, self.width);
            }
            _ => return Err("unsupported AArch64 SSA value".into()),
        }
        Ok(())
    }
}

fn wide(width: Width) -> u8 {
    u8::from(width == Width::Double)
}

fn reserve_frame(code: &mut Encoding, mut slots: usize) {
    const PAGE: usize = 4096 / 16;
    while slots >= PAGE {
        adjust(code, STACK, STACK, -4096);
        code.push(Operation::Probe);
        slots -= PAGE;
    }
    adjust(code, STACK, STACK, -(slots as i32 * 16));
}

fn local_offset(slot: usize) -> i32 {
    -((slot as i32 + 1) * 16)
}

fn store(code: &mut Encoding, slot: usize, width: Width) {
    adjust(code, SCRATCH, FRAME, local_offset(slot));
    store_pair(code, width);
}

fn load_pair(code: &mut Encoding, register: u8, width: Width) {
    code.operand(Operation::Load, register, 0, 0);
    if width == Width::Double {
        code.operand(Operation::Load, register + 1, 1, 0);
    }
}

fn store_pair(code: &mut Encoding, width: Width) {
    code.operand(Operation::Store, wide(width), 0, 0);
}

fn adjust(code: &mut Encoding, destination: u8, source: u8, offset: i32) {
    if offset != 0 || destination != source {
        code.operand(Operation::Adjust, destination, source, offset as i64 as u64);
    }
}

fn relocate(field: &mut [u8], site: relocations::Relocation) -> Answer<()> {
    let relocations::Relocation {
        offset,
        target,
        conditional,
    } = site;
    let width = if conditional { 19 } else { 26 };
    let displacement = target as i64 - offset as i64;
    if displacement % 4 != 0 {
        return Err("unaligned AArch64 branch target".into());
    }
    let distance = displacement / 4;
    let limit = 1i64 << (width - 1);
    if !(-limit..limit).contains(&distance) {
        return Err("AArch64 branch is out of range".into());
    }
    let mut word = u32::from_le_bytes(field.try_into().unwrap());
    let immediate = (distance as u32) & ((1 << width) - 1);
    word |= immediate << if conditional { 5 } else { 0 };
    field.copy_from_slice(&word.to_le_bytes());
    Ok(())
}
