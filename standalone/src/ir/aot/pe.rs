use super::{Answer, Program, Width, aarch64 as arm, ssa, x86_64 as x86};

pub(in crate::ir) fn x86_64(
    module: &ssa::Module,
    width: Width,
    compiler: &Program,
) -> Answer<Vec<u8>> {
    let startup = [
        0x89, 0xc1, // mov ecx, eax
        0x83, 0xf1, 0x01, // xor ecx, 1
        0x48, 0x83, 0xec, 0x28, // allocate Win64 shadow space and align rsp
        0xff, 0x15, 0, 0, 0, 0, // call qword [rip + IAT displacement]
        0x0f, 0x0b, // ud2 if ExitProcess returns
    ];
    let code = x86(module, &startup, width, compiler)?;
    compiler.text_entry(
        "a_link_windows_pe",
        &[&code, b"x86_64"],
        &mut crate::no_solver,
    )
}

pub(in crate::ir) fn aarch64(
    module: &ssa::Module,
    width: Width,
    compiler: &Program,
) -> Answer<Vec<u8>> {
    let startup = [
        0xd2800021, // mov x1, #1
        0xca010000, // eor x0, x0, x1
        0x90000010, // adrp x16, import page
        0xf9400210, // ldr x16, [x16, IAT offset]
        0xd63f0200, // blr x16
        0xd4200000, // brk if ExitProcess returns
    ];
    let code = arm::machine_code(module, &[], &startup, width)?;
    let code: Vec<u8> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    compiler.text_entry(
        "a_link_windows_pe",
        &[&code, b"aarch64"],
        &mut crate::no_solver,
    )
}
