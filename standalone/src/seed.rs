use crate::ir::{Answer, Program};
use std::hint::black_box;

pub(crate) mod codesign;
mod target;

const PREFIX: &[u8] = b"\0amber-compiler-image:v1\x1e\r\n";
const SUFFIX: &[u8] = b"\r\n\x1fend-amber-compiler-image\0";
const CAPACITY: usize = 4 * 1024 * 1024;
const PAYLOAD: usize = PREFIX.len() + 4;
const BLOCK: usize = PAYLOAD + CAPACITY + SUFFIX.len();
const SEED: &[u8] = include_bytes!("../seed/compiler.ir");

#[used]
static LINKED_COMPILER: [u8; BLOCK] = initial_template();

const fn initial_template() -> [u8; BLOCK] {
    assert!(SEED.len() <= CAPACITY);
    let mut block = [0xff; BLOCK];
    let mut offset = 0;
    while offset < PREFIX.len() {
        block[offset] = PREFIX[offset];
        offset += 1;
    }
    let size = (SEED.len() as u32).to_le_bytes();
    let mut index = 0;
    while index < size.len() {
        block[offset + index] = size[index];
        index += 1;
    }
    index = 0;
    while index < SEED.len() {
        block[PAYLOAD + index] = SEED[index];
        index += 1;
    }
    index = 0;
    while index < SUFFIX.len() {
        block[PAYLOAD + CAPACITY + index] = SUFFIX[index];
        index += 1;
    }
    block
}

pub fn compiler() -> Answer<Program> {
    Program::read(embedded()?)
}

pub fn embedded() -> Answer<&'static [u8]> {
    // The linker can replace the image after the runtime has been built.
    let block = black_box(&LINKED_COMPILER);
    image(block)
}

pub fn link(mut executable: Vec<u8>, compiled: &[u8]) -> Answer<Vec<u8>> {
    if compiled.len() > CAPACITY {
        return Err("compiler IR exceeds the runtime template capacity".into());
    }
    let mut blocks = executable
        .windows(PREFIX.len())
        .enumerate()
        .filter_map(|(offset, marker)| {
            if marker != PREFIX {
                return None;
            }
            let block = executable.get(offset..offset + BLOCK)?;
            block.ends_with(SUFFIX).then_some(offset)
        });
    let offset = blocks
        .next()
        .ok_or("runtime template has no compiler image")?;
    if blocks.next().is_some() {
        return Err("runtime template has multiple compiler images".into());
    }
    let record = &mut executable[offset..offset + BLOCK];
    image(record)?;
    record[PREFIX.len()..PAYLOAD].copy_from_slice(&(compiled.len() as u32).to_le_bytes());
    record[PAYLOAD..PAYLOAD + CAPACITY].fill(0xff);
    record[PAYLOAD..PAYLOAD + compiled.len()].copy_from_slice(compiled);
    if target::macho(&executable) {
        codesign::refresh(&mut executable)?;
    }
    Ok(executable)
}

pub fn link_application(template: Vec<u8>, image: &[u8], target: &str) -> Answer<Vec<u8>> {
    if !target::identifies(&template, target) {
        return Err(format!(
            "E_RUNTIME_TEMPLATE: executable template does not match {target}"
        ));
    }
    link(template, image)
}

fn image(block: &[u8]) -> Answer<&[u8]> {
    let len = u32::from_le_bytes(block[PREFIX.len()..PAYLOAD].try_into().unwrap()) as usize;
    if len == 0 || len > CAPACITY {
        return Err("invalid length in the linked compiler image".into());
    }
    Ok(&block[PAYLOAD..PAYLOAD + len])
}
