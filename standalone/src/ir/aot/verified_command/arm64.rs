use super::{
    Answer, Encoder, IntegerGuard, VerifiedCommand, Width, argument_words, link_elf, runtime_slot, ssa,
};
use crate::ir::aot::native_command::arm64::{
    FRAME_ENTER, FRAME_LEAVE, RETURN, access, branch, entry_abi, load_word,
};

pub(in crate::ir) fn emit(
    module: &ssa::Module,
    command: &VerifiedCommand<'_>,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let guard = command
        .guard
        .as_ref()
        .ok_or("missing fixed-width command guard")?;
    let words = module.functions[&module.entry].returns.len();
    let mut prefix = Vec::new();
    let entry = reserve_reference(&mut prefix);
    let name = reserve_reference(&mut prefix);
    load_word(&mut prefix, 2, guard.arity as u32);
    prefix.push(0x910003e3); // mov x3, sp (Linux process arguments)
    let output = reserve_reference(&mut prefix);
    load_word(&mut prefix, 5, words as u32);
    let domain = reserve_reference(&mut prefix);
    let call = prefix.len();
    prefix.extend([0, 0xd4200000]); // bl amber_entry; brk #0

    // The embedded runner uses PC-relative code and read-only constants.
    while prefix.len() % 4 != 0 {
        prefix.push(0xd503201f); // nop
    }
    let runtime = prefix.len() * 4;
    prefix[call] = branch(0x94000000, call * 4, runtime)?;
    append(&mut prefix, include_bytes!("entry-aarch64.bin"));
    let name_data = prefix.len() * 4;
    let mut bytes = command.name.as_bytes().to_vec();
    bytes.push(0);
    append(&mut prefix, &bytes);
    let output_data = prefix.len() * 4;
    bytes.clear();
    bytes.push(u8::from(command.fault_safe));
    bytes.extend(&command.output);
    append(&mut prefix, &bytes);
    if prefix.len() % 2 != 0 {
        prefix.push(0);
    }
    let guard_data = prefix.len() * 4;
    append(&mut prefix, &guard_bytes(guard));

    let imports = module
        .imports
        .iter()
        .map(|(&index, &import)| {
            let address = prefix.len() * 4;
            prefix.extend([FRAME_ENTER, 0x910003fd, 0xaa1303e0]); // mov x29,sp; mov x0,x19
            let arguments = import.arguments();
            for argument in 0..arguments {
                prefix.push(access(
                    true, 1 + argument as u32, 29, 16 * (arguments - argument),
                )?);
            }
            prefix.push(access(true, 16, 19, runtime_slot(import)? as usize)?);
            prefix.extend([0xd63f0200, FRAME_LEAVE, RETURN]); // blr x16
            Ok((index, address))
        })
        .collect::<Answer<_>>()?;

    let checked = prefix.len() * 4;
    relocate(&mut prefix, entry, checked, 0)?;
    relocate(&mut prefix, name, name_data, 1)?;
    relocate(&mut prefix, output, output_data, 4)?;
    relocate(&mut prefix, domain, guard_data, 6)?;
    let capacity = argument_words(module, module.entry, guard.arity);
    let mut result = entry_abi(&mut prefix, guard.arity, capacity, words)?;
    result.insert(result.len() - 1, 0x52800020); // mov w0, #1 (input accepted)
    let code =
        crate::ir::aot::aarch64::emit_entry(module, &prefix, &result, &imports, Width::Word, encoder)?;
    link_elf(encoder.compiler, &code, b"aarch64")
}

fn append(code: &mut Vec<u32>, bytes: &[u8]) {
    for word in bytes.chunks(4) {
        let mut padded = [0; 4];
        padded[..word.len()].copy_from_slice(word);
        code.push(u32::from_le_bytes(padded));
    }
}

fn reserve_reference(code: &mut Vec<u32>) -> usize {
    let index = code.len();
    code.extend([0; 4]);
    index
}

fn relocate(code: &mut [u32], index: usize, target: usize, register: u32) -> Answer<()> {
    let offset =
        u32::try_from(target - index * 4).map_err(|_| "ARM64 command data offset exceeds 32 bits")?;
    code[index] = 0x10000000 | register; // adr xN, .
    code[index + 1] = 0x52800010 | ((offset & 0xffff) << 5); // movz w16, offset_low
    code[index + 2] = 0x72a00010 | ((offset >> 16) << 5); // movk w16, offset_high, lsl #16
    code[index + 3] = 0x8b100000 | (register << 5) | register; // add xN, xN, x16
    Ok(())
}

fn guard_bytes(guard: &IntegerGuard) -> Vec<u8> {
    let mut bytes = (guard.branches.len() as u64).to_le_bytes().to_vec();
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
    bytes
}
