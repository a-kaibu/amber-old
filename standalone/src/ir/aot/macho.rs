use super::{Answer, Encoder, Width, aarch64, ssa};
use sha2::{Digest, Sha256};

pub(in crate::ir) fn executable(
    module: &ssa::Module,
    width: Width,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let prologue = [0xa9bf7bfd]; // save fp and the return address supplied by dyld
    let startup = [
        0xd2800021, // mov x1, #1
        0xca010000, // eor x0, x0, x1
        0xa8c17bfd, // restore fp and lr
        0xd65f03c0, // return to dyld with the exit status
    ];
    let code = aarch64::machine_code(module, &prologue, &startup, width, encoder)?;
    let identity = Sha256::digest(&code);
    let mut image = encoder.compiler.text_entry(
        "a_link_macos_macho",
        &[&code, &identity[..16]],
        &mut crate::no_solver,
    )?;
    crate::seed::codesign::refresh(&mut image)?;
    Ok(image)
}
