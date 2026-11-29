use super::{Answer, BTreeSet, Builtin, Op, Program, Value, elf_executable};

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
        let function = &program.functions[index];
        let params = program.symbols.signatures[index].inputs.len();
        code.extend([0xa9bf7bfd, 0x910003fd]); // stp fp, lr, [sp, #-16]!; mov fp, sp
        adjust(
            &mut code,
            STACK,
            STACK,
            -(function.locals.len() as i32 * 16),
        );
        for local in 0..params {
            adjust(
                &mut code,
                SCRATCH,
                FRAME,
                (16 + (params - 1 - local) * 16) as i32,
            );
            code.push(0xf9400120); // ldr x0, [x9]
            store(&mut code, local);
        }
        let mut offsets = Vec::with_capacity(function.code.len() + 1);
        let mut branches = Vec::new();
        for op in &function.code {
            offsets.push(code.len());
            match *op {
                Op::Constant(Value::Bool(value)) => {
                    movz(&mut code, 0, u32::from(value));
                    push(&mut code);
                }
                Op::Constant(Value::Int(ref value)) => {
                    let value = i64::try_from(value.as_ref()).expect("bounded scalar constant");
                    materialize(&mut code, value as u64);
                    push(&mut code);
                }
                Op::Local(slot) => {
                    adjust(&mut code, SCRATCH, FRAME, local_offset(slot));
                    code.push(0xf9400120); // ldr x0, [x9]
                    push(&mut code);
                }
                Op::Bind(slot) => {
                    pop(&mut code, 0);
                    store(&mut code, slot);
                }
                Op::Call(target, count) => {
                    calls.push((code.len(), target));
                    code.push(0x94000000);
                    adjust(&mut code, STACK, STACK, count as i32 * 16);
                    push(&mut code);
                }
                Op::Jump(target) => {
                    branches.push((code.len(), target, false));
                    code.push(0x14000000);
                }
                Op::Branch { when, to, .. } => {
                    pop(&mut code, 0);
                    branches.push((code.len(), to, true));
                    code.push(if when { 0xb5000000 } else { 0xb4000000 });
                }
                Op::Return => {
                    pop(&mut code, 0);
                    code.extend([0x910003bf, 0xa8c17bfd, 0xd65f03c0]); // mov sp, fp; ldp fp, lr, [sp], #16; ret
                }
                Op::Builtin(operation, _) => scalar(&mut code, operation),
                _ => unreachable!("validated scalar AOT operation"),
            }
        }
        offsets.push(code.len());
        code.push(0xd4200000); // brk if a function falls through
        for (at, target, conditional) in branches {
            relocate(&mut code, at, offsets[target], conditional)?;
        }
    }
    for (at, target) in calls {
        relocate(&mut code, at, labels[target], false)?;
    }
    Ok(code)
}

fn scalar(code: &mut Vec<u32>, operation: Builtin) {
    use Builtin::*;
    match operation {
        Not => {
            pop(code, 0);
            invert(code);
        }
        Neg => {
            pop(code, 0);
            code.push(0xcb0003e0); // neg x0, x0
        }
        _ => {
            pop(code, 1);
            pop(code, 0);
            match operation {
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
    }
    push(code);
}

fn materialize(code: &mut Vec<u32>, value: u64) {
    movz(code, 0, u32::from(value as u16));
    for halfword in 1..4 {
        let part = (value >> (halfword * 16)) as u16;
        if part != 0 {
            code.push(0xf2800000 | (halfword << 21) | (u32::from(part) << 5)); // movk x0, part, lsl shift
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

fn pop(code: &mut Vec<u32>, dest: u32) {
    code.push(0xf84107e0 | dest); // ldr xN, [sp], #16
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
