use super::{Answer, BTreeSet, Builtin, Op, Program, Value};

pub(in crate::ir) mod aarch64;
pub(in crate::ir) mod macho;
pub(in crate::ir) mod pe;

pub(super) fn elf(program: &Program, entry: usize, reachable: &BTreeSet<usize>) -> Answer<Vec<u8>> {
    let startup = [
        0x89, 0xc7, // mov edi, eax
        0x83, 0xf7, 0x01, // xor edi, 1 (true exits with status zero)
        0xb8, 60, 0, 0, 0, // mov eax, SYS_exit
        0x0f, 0x05, // syscall
    ];
    let code = x86_64(program, entry, reachable, &startup)?;
    Ok(elf_executable(&code, 62, 4096))
}

fn x86_64(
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
        let function = &program.functions[index];
        let arity = program.symbols.signatures[index].inputs.len();
        code.extend([0x55, 0x48, 0x89, 0xe5]); // push rbp; mov rbp, rsp
        stack_adjust(&mut code, 0xec, function.locals.len());
        for local in 0..arity {
            code.extend([0x48, 0x8b, 0x85]); // mov rax, [rbp + disp32]
            emit_disp(&mut code, (16 + (arity - 1 - local) * 8) as i32);
            store_local(&mut code, local);
        }
        let mut offsets = Vec::with_capacity(function.code.len() + 1);
        let mut branches = Vec::new();
        for op in &function.code {
            offsets.push(code.len());
            match *op {
                Op::Constant(Value::Bool(value)) => code.extend([0x6a, u8::from(value)]),
                Op::Local(local) => {
                    code.extend([0xff, 0xb5]); // push [rbp + disp32]
                    emit_disp(&mut code, local_disp(local));
                }
                Op::Bind(local) => {
                    code.push(0x58);
                    store_local(&mut code, local);
                }
                Op::Call(target, count) => {
                    code.push(0xe8);
                    calls.push((relocation(&mut code), target));
                    stack_adjust(&mut code, 0xc4, count);
                    code.push(0x50);
                }
                Op::Jump(target) => {
                    code.push(0xe9);
                    branches.push((relocation(&mut code), target));
                }
                Op::Branch { when, to, .. } => {
                    code.extend([0x58, 0x85, 0xc0, 0x0f, if when { 0x85 } else { 0x84 }]);
                    branches.push((relocation(&mut code), to));
                }
                Op::Return => code.extend([0x58, 0xc9, 0xc3]), // pop rax; leave; ret
                Op::Builtin(Builtin::Not, _) => code.extend([0x58, 0x83, 0xf0, 0x01, 0x50]),
                Op::Builtin(operation @ (Builtin::Equal | Builtin::Different), _) => {
                    code.extend([0x59, 0x58, 0x31, 0xc8]); // pop rcx; pop rax; xor eax, ecx
                    if matches!(operation, Builtin::Equal) {
                        code.extend([0x83, 0xf0, 0x01]);
                    }
                    code.push(0x50);
                }
                _ => unreachable!("validated Boolean operations"),
            }
        }
        offsets.push(code.len());
        code.extend([0x0f, 0x0b]); // ud2 if execution reaches an invalid fallthrough
        for (offset, target) in branches {
            relocate(&mut code, offset, offsets[target])?;
        }
    }
    for (offset, target) in calls {
        relocate(&mut code, offset, labels[target])?;
    }
    Ok(code)
}

fn stack_adjust(code: &mut Vec<u8>, opcode: u8, slots: usize) {
    if slots != 0 {
        code.extend([0x48, 0x81, opcode]);
        emit_disp(code, (slots * 8) as i32);
    }
}

fn local_disp(slot: usize) -> i32 {
    -((slot as i32 + 1) * 8)
}

fn store_local(code: &mut Vec<u8>, slot: usize) {
    code.extend([0x48, 0x89, 0x85]); // mov [rbp + disp32], rax
    emit_disp(code, local_disp(slot));
}

fn emit_disp(code: &mut Vec<u8>, displacement: i32) {
    code.extend(displacement.to_le_bytes());
}

fn relocation(code: &mut Vec<u8>) -> usize {
    let offset = code.len();
    emit_disp(code, 0);
    offset
}

fn relocate(code: &mut [u8], offset: usize, label: usize) -> Answer<()> {
    let relative = i32::try_from(label as i64 - (offset as i64 + 4))
        .map_err(|_| "x86-64 branch is out of range")?;
    code[offset..offset + 4].copy_from_slice(&relative.to_le_bytes());
    Ok(())
}

fn elf_executable(code: &[u8], machine: u16, page_alignment: u64) -> Vec<u8> {
    const HEADER_SIZE: u64 = 64;
    const PROGRAM_HEADER_SIZE: u64 = 56;
    const IMAGE_BASE: u64 = 0x400000;
    let entry = HEADER_SIZE + 2 * PROGRAM_HEADER_SIZE;
    let size = entry + code.len() as u64;
    let mut elf = Vec::with_capacity(size as usize);
    elf.extend(*b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
    elf.extend(2u16.to_le_bytes()); // ET_EXEC
    elf.extend(machine.to_le_bytes());
    elf.extend(1u32.to_le_bytes()); // EV_CURRENT
    elf.extend((IMAGE_BASE + entry).to_le_bytes());
    elf.extend(HEADER_SIZE.to_le_bytes());
    elf.extend(0u64.to_le_bytes()); // no section header table
    elf.extend(0u32.to_le_bytes());
    elf.extend((HEADER_SIZE as u16).to_le_bytes());
    elf.extend((PROGRAM_HEADER_SIZE as u16).to_le_bytes());
    elf.extend(2u16.to_le_bytes());
    elf.extend([0; 6]);

    elf.extend(1u32.to_le_bytes()); // PT_LOAD
    elf.extend(5u32.to_le_bytes()); // PF_R | PF_X
    for value in [0, IMAGE_BASE, IMAGE_BASE, size, size, page_alignment] {
        elf.extend(value.to_le_bytes());
    }
    elf.extend(0x6474e551u32.to_le_bytes()); // PT_GNU_STACK
    elf.extend(6u32.to_le_bytes()); // PF_R | PF_W
    elf.extend([0; 40]);
    elf.extend(16u64.to_le_bytes());
    debug_assert_eq!(elf.len(), entry as usize);
    elf.extend_from_slice(code);
    elf
}

pub(super) fn wasm(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
    component: bool,
) -> Answer<Vec<u8>> {
    let mut function_indexes = vec![0; program.functions.len()];
    let mut types = Vec::new();
    let mut functions = Vec::new();
    let mut bodies = Vec::new();
    uleb(&mut types, reachable.len());
    let count = reachable.len() + usize::from(component);
    uleb(&mut functions, count);
    uleb(&mut bodies, count);
    for (number, &source_index) in reachable.iter().enumerate() {
        function_indexes[source_index] = number;
        let arity = program.symbols.signatures[source_index].inputs.len();
        types.push(0x60); // function type
        uleb(&mut types, arity);
        types.extend(std::iter::repeat_n(0x7f, arity)); // i32 parameters
        types.extend([1, 0x7f]); // one i32 result
        uleb(&mut functions, number);
    }
    for &index in reachable {
        let arity = program.symbols.signatures[index].inputs.len();
        let instructions = &program.functions[index].code;
        let locals = program.functions[index].locals.len() - arity;
        let mut body = Vec::new();
        if locals == 0 {
            body.push(0);
        } else {
            body.push(1);
            uleb(&mut body, locals);
            body.push(0x7f);
        }
        wasm_ops(
            &mut body,
            instructions,
            0,
            instructions.len(),
            &function_indexes,
        )?;
        body.extend([0x00, 0x0b]); // unreachable fallthrough; end the function
        uleb(&mut bodies, body.len());
        bodies.extend(body);
    }
    let mut exported = function_indexes[entry];
    if component {
        // Canonical ABI result<(), ()> uses 0 for success and 1 for error.
        uleb(&mut functions, function_indexes[entry]);
        let mut wrapper = vec![0, 0x10]; // zero locals; call
        uleb(&mut wrapper, function_indexes[entry]);
        wrapper.extend([0x45, 0x0b]); // i32.eqz; end
        uleb(&mut bodies, wrapper.len());
        bodies.extend(wrapper);
        exported = reachable.len();
    }
    let mut exports = vec![1, 4];
    exports.extend(b"main");
    exports.push(0); // function export
    uleb(&mut exports, exported);

    let mut module = b"\0asm\x01\0\0\0".to_vec();
    for (number, section) in [(1, types), (3, functions), (7, exports), (10, bodies)] {
        wasm_section(&mut module, number, &section);
    }
    Ok(if component {
        wasi_component(&module)
    } else {
        module
    })
}

fn wasm_section(output: &mut Vec<u8>, id: u8, bytes: &[u8]) {
    output.push(id);
    uleb(output, bytes.len());
    output.extend_from_slice(bytes);
}

fn wasi_component(core: &[u8]) -> Vec<u8> {
    let mut component = b"\0asm\x0d\0\x01\0".to_vec();
    wasm_section(&mut component, 1, core); // embed one core module
    wasm_section(&mut component, 2, &[1, 0, 0, 0]); // instantiate module 0
    let mut alias = vec![1, 0, 0, 1, 0, 4]; // alias core instance 0's function "main"
    alias.extend(b"main");
    wasm_section(&mut component, 6, &alias);
    wasm_section(&mut component, 7, &[2, 0x6a, 0, 0, 0x40, 0, 0, 0]); // result and () -> result
    wasm_section(&mut component, 8, &[1, 0, 0, 0, 0, 1]); // lift core function 0 as component type 1
    let mut instance = vec![1, 1, 1, 0, 3]; // one inline instance with one function export
    instance.extend(b"run");
    instance.extend([1, 0]);
    wasm_section(&mut component, 5, &instance);
    let interface = b"wasi:cli/run@0.2.0";
    let mut exports = vec![1, 0];
    uleb(&mut exports, interface.len());
    exports.extend(interface);
    exports.extend([5, 0, 0]); // export instance 0 with its inferred type
    wasm_section(&mut component, 11, &exports);
    component
}

fn wasm_ops(
    code: &mut Vec<u8>,
    ops: &[Op],
    mut start: usize,
    stop: usize,
    functions: &[usize],
) -> Answer<()> {
    while start < stop {
        match ops[start] {
            Op::Constant(Value::Bool(value)) => code.extend([0x41, u8::from(value)]),
            Op::Local(index) => {
                code.push(0x20);
                uleb(code, index);
            }
            Op::Bind(index) => {
                code.push(0x21);
                uleb(code, index);
            }
            Op::Call(index, _) => {
                code.push(0x10);
                uleb(code, functions[index]);
            }
            Op::Return => code.push(0x0f),
            Op::Builtin(Builtin::Not, _) => code.push(0x45),
            Op::Builtin(Builtin::Equal, _) => code.push(0x46),
            Op::Builtin(Builtin::Different, _) => code.push(0x47),
            Op::Branch {
                when,
                to,
                yields_bool,
            } => {
                let Op::Jump(end) = ops[to - 1] else {
                    return Err("invalid structured branch".into());
                };
                if when {
                    code.push(0x45); // i32.eqz
                }
                code.extend([0x04, if yields_bool { 0x7f } else { 0x40 }]);
                wasm_ops(code, ops, start + 1, to - 1, functions)?;
                code.push(0x05); // else
                wasm_ops(code, ops, to, end, functions)?;
                code.push(0x0b); // end
                start = end;
                continue;
            }
            _ => return Err("unexpected instruction in a structured branch".into()),
        }
        start += 1;
    }
    Ok(())
}

fn uleb(bytes: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        bytes.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}
