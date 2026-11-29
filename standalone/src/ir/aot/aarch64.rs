use super::{Answer, Builtin, Program, Value, Width, link_elf, ssa};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;

const FRAME: u32 = 29;
const STACK: u32 = 31;
const SCRATCH: u32 = 9;

pub(in crate::ir) fn elf(
    module: &ssa::Module,
    width: Width,
    compiler: &Program,
) -> Answer<Vec<u8>> {
    let mut startup = Vec::new();
    invert(&mut startup);
    movz(&mut startup, 8, 93); // Linux SYS_exit
    startup.push(0xd4000001); // svc #0
    let code = machine_code(module, &[], &startup, width)?;
    let machine_code: Vec<u8> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    link_elf(compiler, &machine_code, b"aarch64")
}

pub(super) fn machine_code(
    module: &ssa::Module,
    prologue: &[u32],
    startup: &[u32],
    width: Width,
) -> Answer<Vec<u32>> {
    let mut code = prologue.to_vec();
    let mut calls = vec![(code.len(), module.entry)];
    code.push(0x94000000); // bl the entry function
    code.extend_from_slice(startup);

    let mut labels = BTreeMap::new();
    for (&index, function) in &module.functions {
        labels.insert(index, code.len());
        let slots = function.slots();
        let params = function.parameters;
        code.extend([0xa9bf7bfd, 0x910003fd]); // stp fp, lr, [sp, #-16]!; mov fp, sp
        reserve_frame(&mut code, slots.count);
        for local in 0..params {
            adjust(
                &mut code,
                SCRATCH,
                FRAME,
                (16 + (params - 1 - local) * 16) as i32,
            );
            code.push(0xf9400120); // ldr x0, [x9]
            if width == Width::Double {
                code.push(0xf9400521); // ldr x1, [x9, #8]
            }
            store(&mut code, slots.get(local), width);
        }
        let mut lowering = Lowering {
            code: &mut code,
            calls: &mut calls,
            function,
            slots,
            width,
        };
        lowering.block(&function.body, None)?;
    }
    for (at, target) in calls {
        relocate(&mut code, at, labels[&target], false)?;
    }
    Ok(code)
}

struct Lowering<'a> {
    code: &'a mut Vec<u32>,
    calls: &'a mut Vec<(usize, usize)>,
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
                        self.value(*value, register as u32)?;
                    }
                    if self.width == Width::Double {
                        double(self.code, *primitive);
                    } else {
                        scalar(self.code, *primitive);
                    }
                    store(self.code, self.slots.get(*result), self.width);
                }
                Instruction::Call(results, function, arguments) => {
                    if results.len() > 1 {
                        reserve_frame(self.code, results.len());
                    }
                    for value in arguments {
                        self.value(*value, 0)?;
                        self.code.push(if self.width == Width::Double {
                            0xa9bf07e0 // stp x0, x1, [sp, #-16]!
                        } else {
                            0xf81f0fe0 // str x0, [sp, #-16]!
                        });
                    }
                    self.calls.push((self.code.len(), *function));
                    self.code.push(0x94000000); // bl
                    adjust(self.code, STACK, STACK, arguments.len() as i32 * 16);
                    self.receive(results);
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.value(*condition, 0)?;
                    let alternate = self.code.len();
                    self.code.push(0xb4000000); // cbz x0, alternate
                    self.block(yes, result.as_deref())?;
                    let join = if matches!(yes.exit, Exit::Continue | Exit::Yield(_)) {
                        let join = self.code.len();
                        self.code.push(0x14000000); // b join
                        Some(join)
                    } else {
                        None
                    };
                    self.relocate_here(alternate, true)?;
                    self.block(no, result.as_deref())?;
                    if let Some(join) = join {
                        self.relocate_here(join, false)?;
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
                            let offset = (16 + (self.function.parameters + index) * 16) as i32;
                            adjust(self.code, SCRATCH, FRAME, offset);
                            store_pair(self.code, self.width);
                        }
                    }
                }
                self.code.extend([0x910003bf, 0xa8c17bfd, 0xd65f03c0]); // mov sp, fp; ldp fp, lr, [sp], #16; ret
            }
            Exit::Unreachable => self.code.push(0xd4200000), // brk
        }
        Ok(())
    }

    fn receive(&mut self, results: &[Id]) {
        match results {
            [result] => store(self.code, self.slots.get(*result), self.width),
            fields => {
                for (index, &result) in fields.iter().enumerate() {
                    adjust(self.code, SCRATCH, STACK, (index * 16) as i32);
                    self.code.push(0xf9400120); // ldr x0, [x9]
                    if self.width == Width::Double {
                        self.code.push(0xf9400521); // ldr x1, [x9, #8]
                    }
                    store(self.code, self.slots.get(result), self.width);
                }
                adjust(self.code, STACK, STACK, (fields.len() * 16) as i32);
            }
        }
    }

    fn relocate_here(&mut self, offset: usize, conditional: bool) -> Answer<()> {
        let label = self.code.len();
        relocate(self.code, offset, label, conditional)
    }

    fn value(&mut self, value: Id, operand: u32) -> Answer<()> {
        let register = if self.width == Width::Double {
            operand * 2
        } else {
            operand
        };
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => {
                movz(self.code, register, u32::from(*value));
                if self.width == Width::Double {
                    movz(self.code, register + 1, 0);
                }
            }
            Some(Value::Int(value)) => {
                let value = i128::try_from(value.as_ref())
                    .map_err(|_| "AArch64 SSA constant exceeds the native arithmetic width")?;
                materialize(self.code, register, value as u64);
                if self.width == Width::Double {
                    materialize(self.code, register + 1, (value >> 64) as u64);
                }
            }
            None => {
                adjust(
                    self.code,
                    SCRATCH,
                    FRAME,
                    local_offset(self.slots.get(value)),
                );
                self.code.push(0xf9400120 | register); // ldr xN, [x9]
                if self.width == Width::Double {
                    self.code.push(0xf9400520 | (register + 1)); // ldr xN+1, [x9, #8]
                }
            }
            _ => return Err("unsupported AArch64 SSA value".into()),
        }
        Ok(())
    }
}

fn scalar(code: &mut Vec<u32>, operation: Builtin) {
    use Builtin::*;
    match operation {
        Not => invert(code),
        Neg => code.push(0xcb0003e0), // neg x0, x0
        Add => code.push(0x8b010000),
        Sub => code.push(0xcb010000),
        Mul => code.push(0x9b017c00),
        comparison => {
            let condition = match comparison {
                Equal | IntEqual => 0,
                Different => 1,
                Less => 0xb,
                LessEqual => 0xd,
                Greater => 0xc,
                GreaterEqual => 0xa,
                _ => unreachable!("validated comparison"),
            };
            code.push(0xeb01001f); // cmp x0, x1
            condition_set(code, condition);
        }
    }
}

fn double(code: &mut Vec<u32>, operation: Builtin) {
    use Builtin::*;
    // Two's complement operands are x1:x0 and x3:x2.
    match operation {
        Not => {
            invert(code);
            movz(code, 1, 0);
        }
        Add => code.extend([0xab020000, 0x9a030021]), // adds x0, x0, x2; adc x1, x1, x3
        Sub => code.extend([0xeb020000, 0xda030021]), // subs x0, x0, x2; sbc x1, x1, x3
        Neg => code.extend([0xeb0003e0, 0xda0103e1]), // negs x0, x0; ngc x1, x1
        Mul => {
            code.push(0x9bc27c04); // umulh x4, x0, x2
            code.push(0x9b021024); // madd x4, x1, x2, x4
            code.push(0x9b001061); // madd x1, x3, x0, x4
            code.push(0x9b027c00); // mul x0, x0, x2
        }
        comparison => {
            let (high, low) = match comparison {
                Equal | IntEqual => (0, 0),
                Different => (1, 1),
                Less => (0xb, 0x3),
                LessEqual => (0xd, 0x9),
                Greater => (0xc, 0x8),
                GreaterEqual => (0xa, 0x2),
                _ => unreachable!("validated double-width comparison"),
            };
            code.extend([0xeb03003f, 0x54000081]); // cmp x1, x3; b.ne to signed condition
            code.push(0xeb02001f); // cmp x0, x2
            condition_set(code, low);
            code.push(0x14000002); // b past signed condition
            condition_set(code, high);
            movz(code, 1, 0);
        }
    }
}

fn condition_set(code: &mut Vec<u32>, condition: u32) {
    code.push(0x9a9f07e0 | ((condition ^ 1) << 12)); // cset x0, condition
}

fn materialize(code: &mut Vec<u32>, register: u32, value: u64) {
    movz(code, register, u32::from(value as u16));
    for halfword in 1..4 {
        let part = (value >> (halfword * 16)) as u16;
        if part != 0 {
            code.push(0xf2800000 | (halfword << 21) | (u32::from(part) << 5) | register);
        }
    }
}

fn movz(code: &mut Vec<u32>, dest: u32, immediate: u32) {
    code.push(0xd2800000 | (immediate << 5) | dest);
}

fn invert(code: &mut Vec<u32>) {
    movz(code, 1, 1);
    code.push(0xca010000); // eor x0, x0, x1
}

fn reserve_frame(code: &mut Vec<u32>, mut slots: usize) {
    const PAGE: usize = 4096 / 16;
    while slots >= PAGE {
        adjust(code, STACK, STACK, -4096);
        code.push(0xf94003ff); // ldr xzr, [sp] probes the next page
        slots -= PAGE;
    }
    adjust(code, STACK, STACK, -(slots as i32 * 16));
}

fn local_offset(slot: usize) -> i32 {
    -((slot as i32 + 1) * 16)
}

fn store(code: &mut Vec<u32>, slot: usize, width: Width) {
    adjust(code, SCRATCH, FRAME, local_offset(slot));
    store_pair(code, width);
}

fn store_pair(code: &mut Vec<u32>, width: Width) {
    code.push(0xf9000120); // str x0, [x9]
    if width == Width::Double {
        code.push(0xf9000521); // str x1, [x9, #8]
    }
}

fn adjust(code: &mut Vec<u32>, dest: u32, mut source: u32, offset: i32) {
    let op = if offset < 0 { 0xd1000000 } else { 0x91000000 };
    let mut magnitude = offset.unsigned_abs();
    while magnitude > 4095 {
        let part = (magnitude >> 12).min(4095);
        code.push(op | (1 << 22) | (part << 10) | (source << 5) | dest);
        source = dest;
        magnitude -= part << 12;
    }
    if magnitude != 0 || dest != source {
        code.push(op | (magnitude << 10) | (source << 5) | dest);
    }
}

fn relocate(code: &mut [u32], at: usize, target: usize, conditional: bool) -> Answer<()> {
    let width = if conditional { 19 } else { 26 };
    let distance = target as i64 - at as i64;
    let limit = 1i64 << (width - 1);
    if !(-limit..limit).contains(&distance) {
        return Err("AArch64 branch is out of range".into());
    }
    let immediate = (distance as u32) & ((1 << width) - 1);
    code[at] |= immediate << if conditional { 5 } else { 0 };
    Ok(())
}
