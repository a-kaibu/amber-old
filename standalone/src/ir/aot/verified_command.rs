use super::{Answer, Encoder, Width, link_elf, ssa, tail::argument_words, x86_code};
use crate::ir::CommandImport;
use crate::proof::VerifiedCommand;
use crate::proof::integer_guard::IntegerGuard;

pub(in crate::ir) mod arm64;

pub(in crate::ir) fn emit(
    module: &ssa::Module,
    command: &VerifiedCommand<'_>,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let guard = command
        .guard
        .as_ref()
        .ok_or("missing fixed-width command guard")?;
    let arity = guard.arity;
    let words = module.functions[&module.entry].returns.len();
    let mut prefix = Vec::new();
    let entry = reference(&mut prefix, &[0x48, 0x8d, 0x3d]); // lea rdi, [rip + checked]
    let name_reference = reference(&mut prefix, &[0x48, 0x8d, 0x35]); // lea rsi, [rip + name]
    prefix.push(0xba); // mov edx, arity
    prefix.extend((arity as u32).to_le_bytes());
    prefix.extend([0x48, 0x89, 0xe1]); // mov rcx, rsp (Linux process arguments)
    let output_reference = reference(&mut prefix, &[0x4c, 0x8d, 0x05]); // lea r8, [rip + layout]
    prefix.extend([0x41, 0xb9]); // mov r9d, result words
    prefix.extend((words as u32).to_le_bytes());
    prefix.extend([0xe8, 2, 0, 0, 0, 0x0f, 0x0b]); // call runner; ud2
    prefix.extend(include_bytes!("verified_command/entry.bin"));
    let label = prefix.len();
    prefix.extend(command.name.as_bytes());
    prefix.push(0);
    let output = prefix.len();
    append_layout(&mut prefix, command, guard);
    let imports = module
        .imports
        .iter()
        .map(|(&index, &import)| {
            let address = prefix.len();
            append_import(&mut prefix, import)?;
            Ok((index, address))
        })
        .collect::<Answer<_>>()?;
    let checked = prefix.len();
    relocate(&mut prefix, name_reference, label)?;
    relocate(&mut prefix, output_reference, output)?;
    relocate(&mut prefix, entry, checked)?;
    prefix.extend([0x49, 0x89, 0xd2]); // mov r10, rdx (guards also use rdx)
    conditions(&mut prefix, guard)?;
    prefix.extend([0x4c, 0x89, 0xd2]); // restore rdx (runtime context)
    let capacity = argument_words(module, module.entry, arity);
    let result = entry_abi(&mut prefix, arity, capacity, words);
    let code = x86_code::emit_entry(module, prefix, &result, &imports, Width::Word, encoder)?;
    link_elf(encoder.compiler, &code, b"x86_64")
}

// The runner knows the arity. It reads one input type byte for each argument
// between the fault flag and the result layout.
fn append_layout(bytes: &mut Vec<u8>, command: &VerifiedCommand<'_>, guard: &IntegerGuard) {
    bytes.push(u8::from(command.fault_safe));
    bytes.extend(guard.input_layout());
    bytes.extend(&command.output);
}

pub(super) fn entry_abi(
    prefix: &mut Vec<u8>,
    arity: usize,
    capacity: usize,
    words: usize,
) -> Vec<u8> {
    prefix.extend([0x41, 0x54, 0x49, 0x89, 0xd4]); // save r12; mov r12, rdx (runtime context)
    prefix.push(0x56); // save the result pointer in rsi across the Amber call
    if words > 1 {
        adjust_stack(prefix, 0xec, words); // sub rsp, result bytes
    }
    for index in 0..arity {
        prefix.extend([0xff, 0xb7]); // push qword [rdi + index * 8]
        prefix.extend(((index * 8) as i32).to_le_bytes());
    }
    for _ in arity..capacity {
        prefix.extend([0x6a, 0]); // push a padding word
    }
    let mut result = Vec::new();
    adjust_stack(&mut result, 0xc4, capacity); // discard Amber arguments and padding
    if words > 1 {
        result.extend([0x48, 0x8b, 0xbc, 0x24]); // mov rdi, [rsp + result bytes]
        result.extend(((words * 8) as i32).to_le_bytes());
        result.extend([0x48, 0x89, 0xe6, 0xb9]); // mov rsi, rsp; mov ecx, result words
        result.extend((words as u32).to_le_bytes());
        result.extend([0xf3, 0x48, 0xa5]); // rep movsq
        adjust_stack(&mut result, 0xc4, words);
    }
    result.push(0x5e); // pop the saved result pointer into rsi
    if words == 1 {
        result.extend([0x48, 0x89, 0x06]); // mov [rsi], rax
    }
    result.extend([0x41, 0x5c, 0xb8, 1, 0, 0, 0, 0xc3]); // pop r12; return true
    result
}

fn adjust_stack(code: &mut Vec<u8>, operation: u8, words: usize) {
    if words != 0 {
        code.extend([0x48, 0x81, operation]);
        code.extend(((words * 8) as i32).to_le_bytes());
    }
}

fn append_import(prefix: &mut Vec<u8>, import: CommandImport) -> Answer<()> {
    // Amber uses its own stack ABI. Align it before calling the runner's C ABI.
    prefix.extend([0x55, 0x48, 0x89, 0xe5, 0x48, 0x83, 0xe4, 0xf0]); // push rbp; mov rbp,rsp; and rsp,-16
    prefix.extend([0x4c, 0x89, 0xe7]); // mov rdi, r12 (runtime context)
    let arguments = import.arguments();
    if arguments >= 1 {
        prefix.extend([0x48, 0x8b, 0x75, (8 + arguments * 8) as u8]); // mov rsi, [rbp + first argument]
    }
    if arguments == 2 {
        prefix.extend([0x48, 0x8b, 0x55, 16]); // mov rdx, [rbp + second argument]
    }
    let offset = runtime_slot(import)?;
    prefix.extend([0x41, 0xff, 0x54, 0x24, offset, 0xc9, 0xc3]); // call [r12 + offset]; leave; ret
    Ok(())
}

fn runtime_slot(import: CommandImport) -> Answer<u8> {
    Ok(match import {
        CommandImport::Clock => 0,
        CommandImport::Random => 8,
        CommandImport::Load => 16,
        CommandImport::Save => 24,
        CommandImport::State => 32,
        CommandImport::Require => 40,
        _ => {
            return Err(
                "E_AOT_ENTRY: effect requires the managed command runtime".into(),
            );
        }
    })
}

fn conditions(code: &mut Vec<u8>, guard: &IntegerGuard) -> Answer<()> {
    let mut rejected = Vec::new();
    let mut accepted = Vec::new();
    for branch in &guard.branches {
        let next_branch = code.len();
        for site in rejected.drain(..) {
            relocate(code, site, next_branch)?;
        }
        for row in &branch.rows {
            code.extend([0x45, 0x31, 0xc0, 0x45, 0x31, 0xc9]); // clear r9:r8
            for &(index, coefficient) in &row.terms {
                code.extend([0x48, 0x8b, 0x87]); // mov rax, [rdi + index * 8]
                code.extend(((index * 8) as i32).to_le_bytes());
                immediate(code, coefficient);
                code.extend([0x48, 0xf7, 0xe9]); // signed imul rcx -> rdx:rax
                code.extend([0x49, 0x01, 0xc0, 0x49, 0x11, 0xd1]); // add r8, rax; adc r9, rdx
            }
            immediate(code, (row.bound >> 64) as i64);
            code.extend([0x49, 0x39, 0xc9]); // cmp r9, rcx (signed high word)
            rejected.push(reference(code, &[0x0f, 0x8f])); // jg next alternative
            let lower_high_word = reference(code, &[0x0f, 0x8c]); // jl next inequality
            immediate(code, row.bound as i64);
            code.extend([0x49, 0x39, 0xc8]); // cmp r8, rcx (unsigned low word)
            rejected.push(reference(code, &[0x0f, 0x87])); // ja next alternative
            let next_row = code.len();
            relocate(code, lower_high_word, next_row)?;
        }
        accepted.push(reference(code, &[0xe9])); // jmp body
    }
    let failure = code.len();
    code.extend([0x31, 0xc0, 0xc3]); // xor eax, eax; ret
    for site in rejected {
        relocate(code, site, failure)?;
    }
    let body = code.len();
    for site in accepted {
        relocate(code, site, body)?;
    }
    Ok(())
}

fn immediate(code: &mut Vec<u8>, value: i64) {
    code.extend([0x48, 0xb9]); // movabs rcx, value
    code.extend(value.to_le_bytes());
}

fn reference(code: &mut Vec<u8>, opcode: &[u8]) -> usize {
    code.extend(opcode);
    let site = code.len();
    code.extend([0; 4]);
    site
}

fn relocate(code: &mut [u8], site: usize, target: usize) -> Answer<()> {
    let displacement = i32::try_from(target as i64 - (site as i64 + 4))
        .map_err(|_| "integer command relocation exceeds rel32")?;
    code[site..site + 4].copy_from_slice(&displacement.to_le_bytes());
    Ok(())
}
