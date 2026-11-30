use crate::ir::command_text::COMPILER_COMMAND;
use crate::ir::{Answer, Program};
use sha2::{Digest, Sha256};
#[cfg(not(feature = "command-runtime"))]
use std::hint::black_box;

pub(crate) mod codesign;
mod runtime_bundle;
mod slots;
mod target;

pub use runtime_bundle::embedded_template;
use slots::{APPLICATION_PREFIX, CAPACITY, COMPILER_PREFIX, SUFFIX, slot_size, slot_size_for};

#[cfg(not(feature = "command-runtime"))]
const SLOT_PREFIX: &[u8] = if cfg!(feature = "application-runtime") {
    APPLICATION_PREFIX
} else {
    COMPILER_PREFIX
};
#[cfg(not(feature = "command-runtime"))]
const EMBEDDED_CAPACITY: usize = if cfg!(all(
    feature = "compact-compiler",
    not(feature = "application-runtime")
)) {
    COMPILER_COMMAND.len()
} else {
    CAPACITY
};
#[cfg(not(feature = "command-runtime"))]
const SLOT_SIZE: usize = slot_size_for(SLOT_PREFIX, EMBEDDED_CAPACITY);
#[cfg(not(any(
    feature = "command-runtime",
    feature = "application-runtime",
    feature = "compact-compiler"
)))]
const SEED: &[u8] = include_bytes!("../seed/compiler.ir");
#[cfg(all(
    feature = "compact-compiler",
    not(any(feature = "command-runtime", feature = "application-runtime"))
))]
const SEED: &[u8] = COMPILER_COMMAND;
#[cfg(all(feature = "application-runtime", not(feature = "command-runtime")))]
const SEED: &[u8] = slots::UNLINKED_APPLICATION;

#[cfg(not(feature = "command-runtime"))]
#[used]
static LINKED_IMAGE: [u8; SLOT_SIZE] = initial_template();

#[cfg(not(feature = "command-runtime"))]
const fn initial_template() -> [u8; SLOT_SIZE] {
    assert!(SEED.len() <= EMBEDDED_CAPACITY);
    let mut block = [0xff; SLOT_SIZE];
    let (prefix, rest) = block.split_at_mut(SLOT_PREFIX.len());
    let (size, rest) = rest.split_at_mut(4);
    let (payload, suffix) = rest.split_at_mut(EMBEDDED_CAPACITY);
    let (seed, _) = payload.split_at_mut(SEED.len());
    prefix.copy_from_slice(SLOT_PREFIX);
    size.copy_from_slice(&(SEED.len() as u32).to_le_bytes());
    seed.copy_from_slice(SEED);
    suffix.copy_from_slice(SUFFIX);
    block
}

pub fn compiler() -> Answer<Program> {
    let image = embedded()?;
    #[cfg(feature = "compiler-runtime")]
    if image == COMPILER_COMMAND {
        let linked = crate::proof::linked_compiler()?.ok_or("missing linked compiler code")?;
        return Ok(Program::linked(linked));
    }
    Program::read(image)
}

pub(crate) fn compiler_identity() -> Answer<[u8; 32]> {
    let image = embedded()?;
    #[cfg(feature = "compiler-runtime")]
    if image == COMPILER_COMMAND
        && let Some(linked) = crate::proof::linked_compiler()?
        && let Some(digest) = linked.image_sha256
    {
        return Ok(digest);
    }
    Ok(Sha256::digest(image).into())
}

#[cfg(not(feature = "command-runtime"))]
pub fn embedded() -> Answer<&'static [u8]> {
    // The linker can replace the image after the runtime has been built.
    image(black_box(&LINKED_IMAGE), SLOT_PREFIX.len())
}

#[cfg(feature = "command-runtime")]
pub fn embedded() -> Answer<&'static [u8]> {
    Err("the command runner has no compiler image".into())
}

pub fn link(executable: Vec<u8>, compiled: &[u8]) -> Answer<Vec<u8>> {
    install(executable, compiled, &[COMPILER_PREFIX])
}

pub(crate) fn prepare_aot(executable: Vec<u8>) -> Answer<Vec<u8>> {
    let size = slot_size_for(COMPILER_PREFIX, COMPILER_COMMAND.len());
    let mut compact = executable.windows(size).filter(|block| {
        block.starts_with(COMPILER_PREFIX)
            && block.ends_with(SUFFIX)
            && image(block, COMPILER_PREFIX.len()).is_ok_and(|marker| marker == COMPILER_COMMAND)
    });
    if compact.next().is_none() {
        return link(executable, COMPILER_COMMAND);
    }
    if compact.next().is_some() {
        return Err(
            "E_RUNTIME_TEMPLATE: template has multiple compact compiler image markers".into(),
        );
    }
    Ok(executable)
}

fn install(mut executable: Vec<u8>, compiled: &[u8], prefixes: &[&[u8]]) -> Answer<Vec<u8>> {
    if compiled.len() > CAPACITY {
        return Err("Amber IR exceeds the runtime template capacity".into());
    }
    let mut blocks = prefixes.iter().flat_map(|&prefix| {
        executable
            .windows(prefix.len())
            .enumerate()
            .filter_map(move |(offset, marker)| (marker == prefix).then_some(offset))
            .filter_map(|offset| {
                let end = offset.checked_add(slot_size(prefix))?;
                let block = executable.get(offset..end)?;
                block
                    .ends_with(SUFFIX)
                    .then_some((offset..end, prefix.len()))
            })
    });
    let (range, prefix_size) = blocks
        .next()
        .ok_or("E_RUNTIME_TEMPLATE: template has no compatible Amber image slot")?;
    if blocks.next().is_some() {
        return Err("E_RUNTIME_TEMPLATE: template has multiple Amber image slots".into());
    }
    let record = &mut executable[range];
    image(record, prefix_size)?;
    let payload = prefix_size + 4;
    record[prefix_size..payload].copy_from_slice(&(compiled.len() as u32).to_le_bytes());
    record[payload..payload + CAPACITY].fill(0xff);
    record[payload..payload + compiled.len()].copy_from_slice(compiled);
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
    install(template, image, &[APPLICATION_PREFIX, COMPILER_PREFIX])
}

pub fn template_name(target: &str) -> Answer<&'static str> {
    slots::RUNTIMES
        .iter()
        .find_map(|&(name, file)| (name == target).then_some(file))
        .ok_or_else(|| format!("E_RUNTIME_TEMPLATE: unknown runtime target {target}"))
}

fn image(block: &[u8], prefix_size: usize) -> Answer<&[u8]> {
    let payload = prefix_size + 4;
    let len = u32::from_le_bytes(block[prefix_size..payload].try_into().unwrap()) as usize;
    if len == 0 || len > block.len() - payload - SUFFIX.len() {
        return Err("invalid length in the linked Amber image".into());
    }
    Ok(&block[payload..payload + len])
}
