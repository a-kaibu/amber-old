use super::{Answer, Builtin, Value, Width, ssa};
use ssa::{Block, Exit, Function, Id, Instruction, Slots};
use std::collections::BTreeMap;

pub(super) fn emit(module: &ssa::Module, startup: &[u8], width: Width) -> Answer<Vec<u8>> {
    let mut code = vec![0xe8]; // call the entry function
    let mut calls = vec![(relocation(&mut code), module.entry)];
    code.extend_from_slice(startup);
    let mut labels = BTreeMap::new();
    for (&index, function) in &module.functions {
        labels.insert(index, code.len());
        let slots = function.slots();
        code.extend([0x55, 0x48, 0x89, 0xe5]); // push rbp; mov rbp, rsp
        reserve_frame(&mut code, slots.count * width.bytes());
        for local in 0..function.parameters {
            let offset = (16 + (function.parameters - 1 - local) * width.bytes()) as i32;
            access(&mut code, 0x8b, 0, offset); // mov rax, [rbp + offset]
            if width == Width::Double {
                access(&mut code, 0x8b, 2, offset + 8);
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
    for (offset, target) in calls {
        relocate(&mut code, offset, labels[&target])?;
    }
    Ok(code)
}

struct Lowering<'a> {
    code: &'a mut Vec<u8>,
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
                        self.value(*value, register as u8)?;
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
                        reserve_frame(self.code, results.len() * self.width.bytes());
                    }
                    for value in arguments {
                        self.value(*value, 0)?;
                        if self.width == Width::Double {
                            self.code.push(0x52); // push rdx
                        }
                        self.code.push(0x50); // push rax
                    }
                    self.code.push(0xe8); // call
                    self.calls.push((relocation(self.code), *function));
                    stack_adjust(self.code, 0xc4, arguments.len() * self.width.bytes());
                    self.receive(results);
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
                    self.block(yes, result.as_deref())?;
                    let join = if matches!(yes.exit, Exit::Continue | Exit::Yield(_)) {
                        self.code.push(0xe9); // jmp
                        Some(relocation(self.code))
                    } else {
                        None
                    };
                    self.relocate_here(alternate)?;
                    self.block(no, result.as_deref())?;
                    if let Some(join) = join {
                        self.relocate_here(join)?;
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
                            access(self.code, 0x89, 0, offset);
                            if self.width == Width::Double {
                                access(self.code, 0x89, 2, offset + 8);
                            }
                        }
                    }
                }
                self.code.extend([0xc9, 0xc3]); // leave; ret
            }
            Exit::Unreachable => self.code.extend([0x0f, 0x0b]), // ud2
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
                    stack_load(self.code, 0, offset);
                    if self.width == Width::Double {
                        stack_load(self.code, 2, offset + 8);
                    }
                    store(self.code, self.slots.get(result), self.width);
                }
                stack_adjust(self.code, 0xc4, fields.len() * bytes);
            }
        }
    }

    fn relocate_here(&mut self, offset: usize) -> Answer<()> {
        let label = self.code.len();
        relocate(self.code, offset, label)
    }

    fn value(&mut self, value: Id, operand: u8) -> Answer<()> {
        let high = if operand == 0 { 2 } else { 8 }; // rdx or r8
        match &self.function.values[value].constant {
            Some(Value::Bool(value)) => {
                immediate(self.code, operand, u64::from(*value));
                if self.width == Width::Double {
                    immediate(self.code, high, 0);
                }
            }
            Some(Value::Int(value)) => {
                let value = i128::try_from(value.as_ref())
                    .map_err(|_| "x86-64 SSA constant exceeds the native arithmetic width")?;
                immediate(self.code, operand, value as u64);
                if self.width == Width::Double {
                    immediate(self.code, high, (value >> 64) as u64);
                }
            }
            None => {
                let offset = local_disp(self.slots.get(value), self.width);
                access(self.code, 0x8b, operand, offset);
                if self.width == Width::Double {
                    access(self.code, 0x8b, high, offset + 8);
                }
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

fn double(code: &mut Vec<u8>, operation: Builtin) {
    use Builtin::*;
    // Two's complement operands are rdx:rax and r8:rcx.
    match operation {
        Not => scalar(code, operation),
        Add => code.extend([0x48, 0x01, 0xc8, 0x4c, 0x11, 0xc2]), // add low; adc high
        Sub => code.extend([0x48, 0x29, 0xc8, 0x4c, 0x19, 0xc2]), // sub low; sbb high
        Neg => code.extend([0x48, 0xf7, 0xd8, 0x48, 0x83, 0xd2, 0, 0x48, 0xf7, 0xda]),
        Mul => {
            code.extend([0x48, 0x0f, 0xaf, 0xd1]); // imul rdx, rcx
            code.extend([0x4c, 0x0f, 0xaf, 0xc0]); // imul r8, rax
            code.extend([0x49, 0x01, 0xd0]); // add r8, rdx
            code.extend([0x48, 0xf7, 0xe1]); // mul rcx
            code.extend([0x4c, 0x01, 0xc2]); // add rdx, r8
        }
        comparison => {
            let (high, low) = match comparison {
                Equal | IntEqual => (0x94, 0x94),
                Different => (0x95, 0x95),
                Less => (0x9c, 0x92),
                LessEqual => (0x9e, 0x96),
                Greater => (0x9f, 0x97),
                GreaterEqual => (0x9d, 0x93),
                _ => unreachable!("validated double-width comparison"),
            };
            code.extend([0x4c, 0x39, 0xc2, 0x75, 11]); // cmp rdx, r8; jne signed condition
            code.extend([0x48, 0x39, 0xc8]); // cmp rax, rcx
            code.extend([0x0f, low, 0xc0, 0x0f, 0xb6, 0xc0, 0xeb, 6]);
            code.extend([0x0f, high, 0xc0, 0x0f, 0xb6, 0xc0]);
            code.extend([0x31, 0xd2]); // xor edx, edx
        }
    }
}

fn reserve_frame(code: &mut Vec<u8>, mut bytes: usize) {
    const PAGE: usize = 4096;
    while bytes >= PAGE {
        stack_adjust(code, 0xec, PAGE);
        code.extend([0xf6, 0x04, 0x24, 0]); // test byte [rsp], 0 probes the next page
        bytes -= PAGE;
    }
    stack_adjust(code, 0xec, bytes);
}

fn stack_adjust(code: &mut Vec<u8>, opcode: u8, bytes: usize) {
    if bytes != 0 {
        code.extend([0x48, 0x81, opcode]);
        displacement(code, bytes as i32);
    }
}

fn local_disp(slot: usize, width: Width) -> i32 {
    -(((slot + 1) * width.bytes()) as i32)
}

fn store(code: &mut Vec<u8>, slot: usize, width: Width) {
    let offset = local_disp(slot, width);
    access(code, 0x89, 0, offset); // mov [rbp + offset], rax
    if width == Width::Double {
        access(code, 0x89, 2, offset + 8);
    }
}

fn access(code: &mut Vec<u8>, opcode: u8, register: u8, offset: i32) {
    code.extend([
        0x48 | ((register >> 3) << 2),
        opcode,
        0x85 | ((register & 7) << 3),
    ]);
    displacement(code, offset);
}

fn stack_load(code: &mut Vec<u8>, register: u8, offset: i32) {
    code.extend([0x48, 0x8b, 0x84 | (register << 3), 0x24]); // mov register, [rsp + offset]
    displacement(code, offset);
}

fn immediate(code: &mut Vec<u8>, register: u8, value: u64) {
    let opcode = 0xb8 + (register & 7);
    if let Ok(value) = u32::try_from(value) {
        if register >= 8 {
            code.push(0x41);
        }
        code.push(opcode);
        code.extend(value.to_le_bytes());
    } else {
        code.extend([0x48 | (register >> 3), opcode]);
        code.extend(value.to_le_bytes());
    }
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
