use super::{Answer, Encoder, Width, link_elf, ssa, tail::argument_words, x86_code};
use crate::ir::CommandImport;
use crate::proof::FixedEntry;
use crate::proof::integer_guard::IntegerGuard;

mod arm64;

pub(in crate::ir) fn emit<'a, 'entry: 'a>(
    module: &ssa::Module,
    entries: impl IntoIterator<Item = &'a FixedEntry<'entry>>,
    dispatch: bool,
    target: &str,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let signature = &module.functions[&module.entry];
    let entries = entries.into_iter().collect::<Vec<_>>();
    let table = command_table(
        &entries,
        signature.parameters,
        signature.returns.len(),
        dispatch,
    );
    match target {
        "x86_64-linux" => x86_64(module, &table, encoder),
        "aarch64-linux" => arm64::emit(module, &table, encoder),
        _ => Err("unsupported freestanding Linux command target".into()),
    }
}

fn x86_64(module: &ssa::Module, table: &[u8], encoder: &Encoder<'_, '_>) -> Answer<Vec<u8>> {
    let signature = &module.functions[&module.entry];
    let mut prefix = Vec::new();
    let entry = reference(&mut prefix, &[0x48, 0x8d, 0x3d]); // lea rdi, [rip + checked]
    let table_reference = reference(&mut prefix, &[0x48, 0x8d, 0x35]); // lea rsi, [rip + table]
    prefix.extend([0x48, 0x89, 0xe2]); // mov rdx, rsp (Linux process arguments)
    prefix.extend([0xe8, 2, 0, 0, 0, 0x0f, 0x0b]); // call runner; ud2
    prefix.extend(include_bytes!("verified_command/entry.bin"));
    prefix.resize(prefix.len().next_multiple_of(8), 0);
    let table_offset = prefix.len();
    prefix.extend_from_slice(table);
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
    relocate(&mut prefix, table_reference, table_offset)?;
    relocate(&mut prefix, entry, checked)?;
    let capacity = argument_words(module, module.entry, signature.parameters);
    let result = entry_abi(
        &mut prefix,
        signature.parameters,
        capacity,
        signature.returns.len(),
    );
    let code = x86_code::emit_entry(module, prefix, &result, &imports, Width::Word, encoder)?;
    link_elf(encoder.compiler, &code, b"x86_64")
}

// Offsets in the table are relative to its beginning, so the same metadata
// works in either ELF and needs no dynamic relocations.
fn command_table(
    entries: &[&FixedEntry<'_>],
    inputs: usize,
    results: usize,
    dispatch: bool,
) -> Vec<u8> {
    let name_bytes = entries
        .iter()
        .map(|entry| entry.name.len())
        .max()
        .unwrap_or(0);
    let mut bytes = Vec::new();
    for word in [
        inputs,
        results,
        entries.len(),
        usize::from(dispatch),
        name_bytes,
    ] {
        bytes.extend((word as u64).to_le_bytes());
    }
    let descriptors = bytes.len();
    bytes.resize(descriptors + entries.len() * 32, 0);
    for (index, entry) in entries.iter().enumerate() {
        let name = bytes.len();
        bytes.extend_from_slice(entry.name.as_bytes());
        bytes.push(0);
        let layout = bytes.len();
        bytes.push(u8::from(entry.fault_safe));
        bytes.extend(entry.guard.input_layout());
        bytes.extend_from_slice(&entry.output);
        bytes.resize(bytes.len().next_multiple_of(8), 0);
        let guard = bytes.len();
        append_guard(&mut bytes, &entry.guard);
        let record = descriptors + index * 32;
        for (field, value) in [name, layout, entry.guard.arity, guard]
            .into_iter()
            .enumerate()
        {
            let offset = record + 8 * field;
            bytes[offset..offset + 8].copy_from_slice(&(value as u64).to_le_bytes());
        }
    }
    bytes
}

fn append_guard(bytes: &mut Vec<u8>, guard: &IntegerGuard) {
    bytes.extend((guard.branches.len() as u64).to_le_bytes());
    for branch in &guard.branches {
        bytes.extend((branch.rows.len() as u64).to_le_bytes());
        for row in &branch.rows {
            bytes.extend((row.terms.len() as u64).to_le_bytes());
            bytes.extend(row.bound.to_le_bytes());
            for &(index, coefficient) in &row.terms {
                bytes.extend((index as u64).to_le_bytes());
                bytes.extend(coefficient.to_le_bytes());
            }
        }
    }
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
            return Err("E_AOT_ENTRY: effect requires the managed command runtime".into());
        }
    })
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
