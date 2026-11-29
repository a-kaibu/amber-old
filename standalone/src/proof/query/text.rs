use crate::ir::Answer;
use num_bigint::BigInt;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

pub(in crate::proof) fn decode(token: &str) -> Option<Vec<u8>> {
    let hex = token.strip_prefix("\"@")?.strip_suffix('"')?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let spelling = hex
        .as_bytes()
        .chunks_exact(2)
        .map(|digits| {
            let high = char::from(digits[0]).to_digit(16)?;
            let low = char::from(digits[1]).to_digit(16)?;
            Some((high * 16 + low) as u8)
        })
        .collect::<Option<Vec<_>>>()?;
    crate::text::unquote(&spelling)
}

pub(crate) fn encode(bytes: &[u8]) -> String {
    let spelling = crate::text::quote(bytes, true);
    let mut token = String::from("\"@");
    for value in spelling.bytes() {
        write!(token, "{value:02x}").expect("writing to String");
    }
    token.push('"');
    token
}

#[derive(Default)]
pub(in crate::proof) struct Model {
    names: BTreeSet<String>,
    literals: BTreeMap<Vec<u8>, usize>,
    tokens: Vec<String>,
}

impl Model {
    pub fn declare(&mut self, name: &str) {
        self.names.insert(name.to_owned());
    }

    pub fn literal(&mut self, token: &str) -> Answer<usize> {
        let bytes = decode(token).ok_or("invalid bytewise text proof literal")?;
        if encode(&bytes) != token {
            return Err("noncanonical bytewise text proof literal".into());
        }
        let index = self.literals.entry(bytes).or_insert_with(|| {
            self.tokens.push(token.to_owned());
            self.tokens.len() - 1
        });
        Ok(*index)
    }

    pub fn value(&self, name: &str, identity: &str) -> Option<String> {
        if !self.names.contains(name) {
            return None;
        }
        let number = identity.parse::<BigInt>().ok()?;
        if let Some(token) = usize::try_from(&number)
            .ok()
            .and_then(|index| self.tokens.get(index))
        {
            return Some(token.clone());
        }
        // Equality only constrains finitely many literal values. Assign every
        // other identity its own valid text, disjoint from all those literals.
        let mut candidate = format!("amber proof text {identity}:").into_bytes();
        while self.literals.contains_key(&candidate) {
            candidate.push(b':');
        }
        Some(encode(&candidate))
    }
}
