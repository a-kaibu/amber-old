use super::slots::{APPLICATION_PREFIX, CAPACITY, SUFFIX, UNLINKED_APPLICATION, slot_size};

type Embedded = (&'static str, &'static [u8], &'static [u8]);
include!(concat!(env!("OUT_DIR"), "/runtime_bundle.rs"));

pub fn embedded_template(target: &str) -> Option<Vec<u8>> {
    let (_, prefix, suffix) = EMBEDDED.iter().find(|entry| entry.0 == target)?;
    let mut template =
        Vec::with_capacity(prefix.len() + suffix.len() + slot_size(APPLICATION_PREFIX));
    template.extend_from_slice(prefix);
    template.extend_from_slice(APPLICATION_PREFIX);
    template.extend_from_slice(&(UNLINKED_APPLICATION.len() as u32).to_le_bytes());
    template.extend_from_slice(UNLINKED_APPLICATION);
    template.resize(template.len() + CAPACITY - UNLINKED_APPLICATION.len(), 0xff);
    template.extend_from_slice(SUFFIX);
    template.extend_from_slice(suffix);
    Some(template)
}
