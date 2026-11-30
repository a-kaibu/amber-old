use super::{Answer, Encoder, Width, link_elf, ssa, x86_code};
use crate::proof::IntegerGuard;

pub(in crate::ir) fn emit(
    module: &ssa::Module,
    name: &str,
    guard: &IntegerGuard,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let arity = guard.arity;
    let mut prefix = Vec::new();
    let entry = reference(&mut prefix, &[0x48, 0x8d, 0x3d]); // lea rdi, [rip + checked]
    let name_reference = reference(&mut prefix, &[0x48, 0x8d, 0x35]); // lea rsi, [rip + name]
    prefix.push(0xba); // mov edx, arity
    prefix.extend((arity as u32).to_le_bytes());
    prefix.extend([0x48, 0x8b, 0x0c, 0x24]); // mov rcx, [rsp] (argc)
    prefix.extend([0xe8, 2, 0, 0, 0, 0x0f, 0x0b]); // call runner; ud2
    prefix.extend(include_bytes!("integer_command/entry.bin"));
    let label = prefix.len();
    prefix.extend(name.as_bytes());
    prefix.push(0);
    let checked = prefix.len();
    relocate(&mut prefix, name_reference, label)?;
    relocate(&mut prefix, entry, checked)?;
    conditions(&mut prefix, guard)?;
    prefix.push(0x56); // save the result pointer in rsi across the Amber call
    for index in 0..arity {
        prefix.extend([0xff, 0xb7]); // push qword [rdi + index * 8]
        prefix.extend(((index * 8) as i32).to_le_bytes());
    }
    let mut result = vec![0x48, 0x81, 0xc4]; // add rsp, arity * 8
    result.extend(((arity * 8) as i32).to_le_bytes());
    result.extend([0x5e, 0x48, 0x89, 0x06, 0xb8, 1, 0, 0, 0, 0xc3]); // pop rsi; store result; return true
    let code = x86_code::emit_entry(module, prefix, &result, Width::Word, encoder)?;
    link_elf(encoder.compiler, &code, b"x86_64")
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
