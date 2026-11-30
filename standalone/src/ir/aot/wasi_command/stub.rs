#![no_std]

// This object is linked separately, so the Rust optimizer cannot assume a
// particular body for either of the Amber linker slots.
#[unsafe(no_mangle)]
pub extern "C" fn amber_metadata(_: u32) -> u32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn amber_invoke(_: u32, _: u32, _: u32) {}
