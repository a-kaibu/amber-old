use super::{Answer, BTreeSet, Builtin, Program, Value, elf_executable, ssa};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};

const FRAME: u32 = 29;
const STACK: u32 = 31;
const SCRATCH: u32 = 9;

pub(in crate::ir) fn elf(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
) -> Answer<Vec<u8>> {
    let mut startup = Vec::new();
    invert(&mut startup);
    movz(&mut startup, 8, 93); // Linux SYS_exit
    startup.push(0xd4000001); // svc #0
    let code = machine_code(program, entry, reachable, &[], &startup)?;
    let machine_code: Vec<u8> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    Ok(elf_executable(&machine_code, 183, 65536))
}

pub(super) fn machine_code(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
    prologue: &[u32],
    startup: &[u32],
) -> Answer<Vec<u32>> {
    let mut code = prologue.to_vec();
    let mut calls = vec![(code.len(), entry)];
    code.push(0x94000000); // bl the entry function
    code.extend_from_slice(startup);

    let mut labels = vec![0; program.functions.len()];
    for &index in reachable {
        labels[index] = code.len();
        let function = Function::lower(program, index, true)?;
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
            store(&mut code, slots.get(local));
        }
        let mut lowering = Lowering {
            code: &mut code,
            calls: &mut calls,
            function: &function,
            slots,
        };
        lowering.block(&function.body, None)?;
    }
    for (at, target) in calls {
        relocate(&mut code, at, labels[target], false)?;
    }
    Ok(code)
}

struct Lowering<'a> {
    code: &'a mut Vec<u32>,
    calls: &'a mut Vec<(usize, usize)>,
    function: &'a Function,
    slots: Slots,
}

impl Lowering<'_> {
    fn block(&mut self, block: &Block, output: Option<Id>) -> Answer<()> {
        for operation in &block.code {
            match operation {
                Instruction::Primitive(result, primitive, arguments) => {
                    for (register, value) in arguments.iter().enumerate() {
                        self.value(*value, register as u32)?;
                    }
                    scalar(self.code, *primitive);
                    store(self.code, self.slots.get(*result));
                }
                Instruction::Call(result, function, arguments) => {
                    for value in arguments {
                        self.value(*value, 0)?;
                        push(self.code);
                    }
                    self.calls.push((self.code.len(), *function));
                    self.code.push(0x94000000); // bl
                    adjust(self.code, STACK, STACK, arguments.len() as i32 * 16);
                    store(self.code, self.slots.get(*result));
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
                    self.block(yes, *result)?;
                    let join = if matches!(yes.exit, Exit::Continue | Exit::Yield(_)) {
                        let join = self.code.len();
                        self.code.push(0x14000000); // b join
                        Some(join)
                    } else {
                        None
                    };
                    self.relocate_here(alternate, true)?;
                    self.block(no, *result)?;
                    if let Some(join) = join {
                        self.relocate_here(join, false)?;
                    }
                }
            }
        }
        match block.exit {
            Exit::Continue => {}
            Exit::Yield(value) => {
                self.value(value, 0)?;
                store(
                    self.code,
                    self.slots.get(output.ok_or("unexpected SSA yield")?),
                );
            }
            Exit::Return(value) => {
                self.value(value, 0)?;
                self.code.extend([0x910003bf, 0xa8c17bfd, 0xd65f03c0]); // mov sp, fp; ldp fp, lr, [sp], #16; ret
            }
            Exit::Unreachable => self.code.push(0xd4200000), // brk
        }
        Ok(())
    }

    fn relocate_here(&mut self, offset: usize, conditional: bool) -> Answer<()> {
        let label = self.code.len();
        relocate(self.code, offset, label, conditional)
    }

    fn value(&mut self, value: Id, register: u32) -> Answer<()> {
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => movz(self.code, register, u32::from(*value)),
            Some(Value::Int(value)) => {
                let value = i64::try_from(value.as_ref())
                    .map_err(|_| "AArch64 SSA constant exceeds signed 64-bit range")?;
                materialize(self.code, register, value as u64);
            }
            None => {
                adjust(
                    self.code,
                    SCRATCH,
                    FRAME,
                    local_offset(self.slots.get(value)),
                );
                self.code.push(0xf9400120 | register); // ldr xN, [x9]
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
            code.push(0x9a9f07e0 | ((condition ^ 1) << 12)); // cset x0, condition
        }
    }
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

fn push(code: &mut Vec<u32>) {
    code.push(0xf81f0fe0); // str x0, [sp, #-16]!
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

fn store(code: &mut Vec<u32>, slot: usize) {
    adjust(code, SCRATCH, FRAME, local_offset(slot));
    code.push(0xf9000120); // str x0, [x9]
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
