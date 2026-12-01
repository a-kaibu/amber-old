use super::super::tail::argument_words;
use super::{Answer, Encoder, FAILURE_IMPORT, Image, Width, ssa};
use crate::ir::{COMMAND_FAILED, COMMAND_PAYLOAD};
use std::collections::BTreeMap;

pub(in crate::ir::aot) const FRAME_ENTER: u32 = 0xa9bf7bfd; // stp x29,x30,[sp,#-16]!
pub(in crate::ir::aot) const FRAME_LEAVE: u32 = 0xa8c17bfd; // ldp x29,x30,[sp],#16
pub(in crate::ir::aot) const RETURN: u32 = 0xd65f03c0;

pub(super) fn link(
    runner: Image,
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
    preserve_template: bool,
) -> Answer<Vec<u8>> {
    let invoke = runner.slot(b"amber-command-invoke-v1", 4, 4)?;
    let metadata = runner.slot(b"amber-command-metadata-v1", 8, 48)?;
    let dispatch = runner.slot(b"amber-command-dispatch-v1", 4, 0)?;
    let base = runner.address();
    let mut code = vec![0]; // branch over runtime trampolines
    let mut imports = BTreeMap::new();
    for (index, operation, arguments, optional) in
        module
            .command_operations()
            .chain([(FAILURE_IMPORT, COMMAND_FAILED, 0, false)])
    {
        imports.insert(index, code.len() * 4);
        trampoline(
            &mut code,
            base,
            dispatch.address,
            operation,
            arguments,
            optional,
        )?;
    }
    code[0] = branch(0x14000000, base, address(base, &code))?;
    let function = &module.functions[&module.entry];
    let capacity = argument_words(module, module.entry, function.parameters);
    let startup = entry_abi(
        &mut code,
        function.parameters,
        capacity,
        function.returns.len(),
    )?;
    let mut code =
        super::super::aarch64::emit_entry(module, &code, &startup, &imports, Width::Word, encoder)?;
    let data = base + code.len();
    code.extend(descriptor);

    let jump = branch(0x14000000, invoke.address, base)?.to_le_bytes();
    let size =
        u32::try_from(descriptor.len()).map_err(|_| "native command descriptor is too large")?;
    let mut copy = Vec::new();
    load_word(&mut copy, 8, size);
    copy.push(0xb4000100); // cbz x0, return_size
    copy.push(adrp(9, metadata.address + 12, data)?);
    copy.push(0x91000129 | ((data as u32 & 0xfff) << 10)); // add x9,x9,#data_offset
    copy.extend([
        0x2a0803ea, // mov w10,w8
        0x3840152b, // ldrb w11,[x9],#1
        0x3800140b, // strb w11,[x0],#1
        0x7100054a, // subs w10,w10,#1
        0x54ffffa1, // b.ne copy_next_byte
        0x2a0803e0, // mov w0,w8
        RETURN,
    ]);
    let copy = copy
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect::<Vec<_>>();
    runner.finish(
        &code,
        (invoke.offset, &jump),
        (metadata.offset, &copy),
        preserve_template,
    )
}

pub(in crate::ir::aot) fn entry_abi(
    code: &mut Vec<u32>,
    arguments: usize,
    capacity: usize,
    words: usize,
) -> Answer<Vec<u32>> {
    code.extend([
        0xa9bf53f3, // stp x19,x20,[sp,#-16]!
        FRAME_ENTER,
        0x910003fd, // mov x29,sp
        0xaa0203f3, // mov x19,x2 (runtime context)
        0xaa0103f4, // mov x20,x1 (result pointer)
    ]);
    if words > 1 {
        stack(code, words * 16, true);
    }
    for argument in 0..arguments {
        code.push(access(true, 9, 0, argument * 8)?); // ldr x9,[x0,#offset]
        code.push(0xf81f0fe9); // str x9,[sp,#-16]!
    }
    stack(code, (capacity - arguments) * 16, true);

    let mut startup = Vec::new();
    stack(&mut startup, capacity * 16, false);
    if words == 1 {
        startup.push(access(false, 0, 20, 0)?);
    } else if words > 1 {
        for field in 0..words {
            startup.push(access(true, 9, 31, field * 16)?);
            startup.push(access(false, 9, 20, field * 8)?);
        }
        stack(&mut startup, words * 16, false);
    }
    startup.extend([FRAME_LEAVE, 0xa8c153f3, RETURN]); // restore x19,x20 and return
    Ok(startup)
}

fn trampoline(
    code: &mut Vec<u32>,
    base: usize,
    dispatch: usize,
    operation: i32,
    arguments: usize,
    optional: bool,
) -> Answer<()> {
    code.extend([FRAME_ENTER, 0x910003fd]); // mov x29,sp
    dispatch_call(code, base, dispatch, operation, arguments)?;
    if optional {
        code.push(access(false, 0, 29, 16 + arguments * 16)?);
        dispatch_call(code, base, dispatch, COMMAND_PAYLOAD, 0)?;
        code.push(access(false, 0, 29, 32 + arguments * 16)?);
    }
    code.extend([FRAME_LEAVE, RETURN]);
    Ok(())
}

fn dispatch_call(
    code: &mut Vec<u32>,
    base: usize,
    dispatch: usize,
    operation: i32,
    arguments: usize,
) -> Answer<()> {
    code.push(0xaa1303e0); // mov x0,x19
    load_word(code, 1, operation as u32);
    for index in 0..3 {
        let register = (2 + index) as u32;
        let word = if index < arguments {
            access(true, register, 29, 16 + (arguments - 1 - index) * 16)?
        } else {
            0xaa1f03e0 | register // mov xN,xzr
        };
        code.push(word);
    }
    code.push(branch(0x94000000, address(base, code), dispatch)?);
    Ok(())
}

pub(in crate::ir::aot) fn load_word(code: &mut Vec<u32>, register: u32, value: u32) {
    code.push(0x52800000 | ((value & 0xffff) << 5) | register);
    code.push(0x72a00000 | ((value >> 16) << 5) | register);
}

fn stack(code: &mut Vec<u32>, mut size: usize, reserve: bool) {
    let op = if reserve { 0xd10003ff } else { 0x910003ff };
    while size >= 4096 {
        code.push(op | (1 << 22) | (1 << 10)); // immediate #1, LSL #12
        if reserve {
            code.push(0xf94003ff); // ldr xzr,[sp] (probe)
        }
        size -= 4096;
    }
    if size != 0 {
        code.push(op | ((size as u32) << 10));
    }
}

pub(in crate::ir::aot) fn access(load: bool, register: u32, bank: u32, offset: usize) -> Answer<u32> {
    if offset % 8 != 0 || offset / 8 >= 4096 {
        return Err("ARM64 command arguments or results exceed the runtime ABI".into());
    }
    let op = if load { 0xf9400000 } else { 0xf9000000 };
    Ok(op | ((offset as u32 / 8) << 10) | (bank << 5) | register)
}

fn address(base: usize, code: &[u32]) -> usize {
    base + code.len() * 4
}

pub(in crate::ir::aot) fn branch(op: u32, source: usize, target: usize) -> Answer<u32> {
    let distance = target as i64 - source as i64;
    if distance % 4 != 0 || !(-(1 << 27)..(1 << 27)).contains(&distance) {
        return Err("ARM64 command branch is out of range".into());
    }
    Ok(op | (((distance / 4) as u32) & 0x03ff_ffff))
}

fn adrp(register: u32, source: usize, target: usize) -> Answer<u32> {
    let pages = (target >> 12) as i64 - (source >> 12) as i64;
    if !(-(1 << 20)..(1 << 20)).contains(&pages) {
        return Err("ARM64 command descriptor is out of range".into());
    }
    let immediate = pages as u32;
    Ok(0x90000000 | ((immediate & 3) << 29) | (((immediate >> 2) & 0x7ffff) << 5) | register)
}
