use super::{Answer, BTreeSet, Builtin, Program, Value, ssa};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};

pub(super) fn emit(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
    startup: &[u8],
) -> Answer<Vec<u8>> {
    let mut code = vec![0xe8]; // call the entry function
    let mut calls = vec![(relocation(&mut code), entry)];
    code.extend_from_slice(startup);
    let mut labels = vec![0; program.functions.len()];
    for &index in reachable {
        labels[index] = code.len();
        let function = Function::lower(program, index, true)?;
        let slots = function.slots();
        code.extend([0x55, 0x48, 0x89, 0xe5]); // push rbp; mov rbp, rsp
        reserve_frame(&mut code, slots.count);
        for local in 0..function.parameters {
            code.extend([0x48, 0x8b, 0x85]); // mov rax, [rbp + disp32]
            displacement(
                &mut code,
                (16 + (function.parameters - 1 - local) * 8) as i32,
            );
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
    for (offset, target) in calls {
        relocate(&mut code, offset, labels[target])?;
    }
    Ok(code)
}

struct Lowering<'a> {
    code: &'a mut Vec<u8>,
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
                        self.value(*value, register as u8)?;
                    }
                    scalar(self.code, *primitive);
                    store(self.code, self.slots.get(*result));
                }
                Instruction::Call(result, function, arguments) => {
                    for value in arguments {
                        self.value(*value, 0)?;
                        self.code.push(0x50); // push rax
                    }
                    self.code.push(0xe8); // call
                    self.calls.push((relocation(self.code), *function));
                    stack_adjust(self.code, 0xc4, arguments.len());
                    store(self.code, self.slots.get(*result));
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.value(*condition, 0)?;
                    self.code.extend([0x85, 0xc0, 0x0f, 0x84]); // test eax, eax; jz
                    let alternate = relocation(self.code);
                    self.block(yes, *result)?;
                    let join = if matches!(yes.exit, Exit::Continue | Exit::Yield(_)) {
                        self.code.push(0xe9); // jmp
                        Some(relocation(self.code))
                    } else {
                        None
                    };
                    self.relocate_here(alternate)?;
                    self.block(no, *result)?;
                    if let Some(join) = join {
                        self.relocate_here(join)?;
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
                self.code.extend([0xc9, 0xc3]); // leave; ret
            }
            Exit::Unreachable => self.code.extend([0x0f, 0x0b]), // ud2
        }
        Ok(())
    }

    fn relocate_here(&mut self, offset: usize) -> Answer<()> {
        let label = self.code.len();
        relocate(self.code, offset, label)
    }

    fn value(&mut self, value: Id, register: u8) -> Answer<()> {
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => {
                self.code.push(0xb8 + register); // mov eax/ecx, imm32
                self.code.extend(u32::from(*value).to_le_bytes());
            }
            Some(Value::Int(value)) => {
                let value = i64::try_from(value.as_ref())
                    .map_err(|_| "x86-64 SSA constant exceeds signed 64-bit range")?;
                self.code.extend([0x48, 0xb8 + register]); // movabs rax/rcx, imm64
                self.code.extend(value.to_le_bytes());
            }
            None => {
                self.code.extend([0x48, 0x8b, 0x85 | (register << 3)]); // mov rax/rcx, [rbp + disp32]
                displacement(self.code, local_disp(self.slots.get(value)));
            }
            _ => return Err("unsupported x86-64 SSA value".into()),
        }
        Ok(())
    }
}

fn scalar(code: &mut Vec<u8>, operation: Builtin) {
    use Builtin::*;
    match operation {
        Not => code.extend([0x83, 0xf0, 0x01]), // xor eax, 1
        Neg => code.extend([0x48, 0xf7, 0xd8]), // neg rax
        Add => code.extend([0x48, 0x01, 0xc8]),
        Sub => code.extend([0x48, 0x29, 0xc8]),
        Mul => code.extend([0x48, 0x0f, 0xaf, 0xc1]),
        comparison => {
            let condition = match comparison {
                Equal | IntEqual => 0x94, // sete
                Different => 0x95,
                Less => 0x9c,
                LessEqual => 0x9e,
                Greater => 0x9f,
                GreaterEqual => 0x9d,
                _ => unreachable!("validated comparison"),
            };
            // cmp rax, rcx; setcc al; movzx eax, al
            code.extend([0x48, 0x39, 0xc8, 0x0f, condition, 0xc0, 0x0f, 0xb6, 0xc0]);
        }
    }
}

fn reserve_frame(code: &mut Vec<u8>, mut slots: usize) {
    const PAGE: usize = 4096 / 8;
    while slots >= PAGE {
        stack_adjust(code, 0xec, PAGE);
        code.extend([0xf6, 0x04, 0x24, 0]); // test byte [rsp], 0 probes the next page
        slots -= PAGE;
    }
    stack_adjust(code, 0xec, slots);
}

fn stack_adjust(code: &mut Vec<u8>, opcode: u8, slots: usize) {
    if slots != 0 {
        code.extend([0x48, 0x81, opcode]);
        displacement(code, (slots * 8) as i32);
    }
}

fn local_disp(slot: usize) -> i32 {
    -((slot as i32 + 1) * 8)
}

fn store(code: &mut Vec<u8>, slot: usize) {
    code.extend([0x48, 0x89, 0x85]); // mov [rbp + disp32], rax
    displacement(code, local_disp(slot));
}

fn displacement(code: &mut Vec<u8>, value: i32) {
    code.extend(value.to_le_bytes());
}

fn relocation(code: &mut Vec<u8>) -> usize {
    let offset = code.len();
    displacement(code, 0);
    offset
}

fn relocate(code: &mut [u8], offset: usize, label: usize) -> Answer<()> {
    let relative = i32::try_from(label as i64 - (offset as i64 + 4))
        .map_err(|_| "x86-64 branch is out of range")?;
    code[offset..offset + 4].copy_from_slice(&relative.to_le_bytes());
    Ok(())
}
