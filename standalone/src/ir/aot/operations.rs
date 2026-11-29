use super::{Answer, Encoder};
use std::ops::Range;

#[derive(Default)]
pub(super) struct Operations<const N: usize>(Vec<u8>);

impl<const N: usize> Operations<N> {
    pub(super) fn index(&self) -> usize {
        self.0.len() / (N + 8)
    }

    pub(super) fn write(&mut self, prefix: [u8; N], operand: u64) -> usize {
        let index = self.index();
        self.0.extend(prefix);
        self.0.extend(operand.to_le_bytes());
        index
    }

    pub(super) fn finish(
        self,
        encoder: &Encoder<'_, '_>,
        entry: &str,
        mut code: Vec<u8>,
        startup: &[u8],
        functions: impl Iterator<Item = usize>,
    ) -> Answer<(Vec<u8>, Vec<Range<usize>>)> {
        let encoded = if encoder.cache.is_some() {
            // Assemble each function before assigning final addresses and applying
            // relocations. The first range holds the shared entry call.
            let mut bytes = Vec::new();
            let mut start = 0;
            for end in functions.chain(std::iter::once(self.index())) {
                let operations = &self.0[start * (N + 8)..end * (N + 8)];
                bytes.extend(encoder.object(entry, &[operations])?);
                start = end;
            }
            bytes
        } else {
            encoder.object(entry, &[&self.0])?
        };
        let mut remaining = encoded.as_slice();
        let mut regions = Vec::with_capacity(self.index());
        for index in 0..self.index() {
            let (length, body) = remaining
                .split_at_checked(2)
                .ok_or("incomplete machine instruction encoding")?;
            let length = u16::from_le_bytes(length.try_into().unwrap());
            let (instruction, rest) = body
                .split_at_checked(length.into())
                .ok_or("truncated machine instruction")?;
            let start = code.len();
            code.extend_from_slice(instruction);
            regions.push(start..code.len());
            if index == 0 {
                code.extend_from_slice(startup);
            }
            remaining = rest;
        }
        if !remaining.is_empty() {
            return Err("unexpected bytes after machine instruction encoding".into());
        }
        Ok((code, regions))
    }
}
