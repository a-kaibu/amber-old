use crate::ir::Answer;
use num_bigint::BigInt;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

pub(in crate::proof) fn is_literal(token: &str) -> bool {
    token
        .strip_prefix('"')
        .and_then(|body| body.strip_suffix('"'))
        .is_some_and(|body| {
            body.starts_with('@') || body.bytes().all(|byte| (b'A'..=b'P').contains(&byte))
        })
}

pub(in crate::proof) fn decode(token: &str) -> Option<Vec<u8>> {
    if token.starts_with("\"@") {
        return decode_legacy(token);
    }
    let body = token.strip_prefix('"')?.strip_suffix('"')?;
    if body.len() % 2 != 0 {
        return None;
    }
    body.as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let digit = |byte: u8| byte.checked_sub(b'A').filter(|&digit| digit < 16);
            Some(digit(pair[0])? * 16 + digit(pair[1])?)
        })
        .collect()
}

fn decode_legacy(token: &str) -> Option<Vec<u8>> {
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
    let mut token = String::with_capacity(2 + 2 * bytes.len());
    token.push('"');
    for &byte in bytes {
        token.push(char::from(b'A' + byte / 16));
        token.push(char::from(b'A' + byte % 16));
    }
    token.push('"');
    token
}

pub(super) fn encode_legacy(bytes: &[u8]) -> String {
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
    bytes: Vec<Vec<u8>>,
    words: BTreeMap<String, Vec<String>>,
    byte_literals: bool,
}

impl Model {
    pub fn declare(&mut self, name: &str) {
        self.names.insert(name.to_owned());
    }

    pub fn literal(&mut self, token: &str) -> Answer<usize> {
        let bytes = decode(token).ok_or("invalid bytewise text proof literal")?;
        let legacy = token.starts_with("\"@");
        if legacy && encode_legacy(&bytes) != token {
            return Err("noncanonical bytewise text proof literal".into());
        }
        self.byte_literals |= !legacy;
        Ok(self.intern(bytes))
    }

    fn intern(&mut self, bytes: Vec<u8>) -> usize {
        *self.literals.entry(bytes).or_insert_with_key(|bytes| {
            self.bytes.push(bytes.clone());
            self.bytes.len() - 1
        })
    }

    pub fn concat(&mut self, left: &str, right: &str) -> Answer<String> {
        self.byte_literals = true;
        let parts = self
            .parts(left)
            .into_iter()
            .chain(self.parts(right))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if parts.len() > 256 {
            return Err("String concatenation exceeds the proof word limit".into());
        }
        let mut word = Vec::new();
        let mut bytes = Vec::new();
        for part in parts {
            let literal = part.parse::<usize>().ok().and_then(|id| self.bytes.get(id));
            if let Some(literal) = literal {
                if bytes.len().saturating_add(literal.len()) > 1024 * 1024 {
                    return Err("String concatenation exceeds the proof byte limit".into());
                }
                bytes.extend(literal);
            } else {
                if !bytes.is_empty() {
                    word.push(self.intern(std::mem::take(&mut bytes)).to_string());
                }
                word.push(part);
            }
        }
        if !bytes.is_empty() {
            word.push(self.intern(bytes).to_string());
        }
        Ok(self.word(word))
    }

    pub fn cancel(&mut self, left: &str, right: &str) -> Option<(String, String)> {
        if !self.words.contains_key(left) && !self.words.contains_key(right) {
            return None;
        }
        let left = self.parts(left);
        let right = self.parts(right);
        let prefix = left
            .iter()
            .zip(&right)
            .take_while(|(left, right)| left == right)
            .count();
        let left = &left[prefix..];
        let right = &right[prefix..];
        let suffix = left
            .iter()
            .rev()
            .zip(right.iter().rev())
            .take_while(|(left, right)| left == right)
            .count();
        if prefix == 0 && suffix == 0 {
            return None;
        }
        let left = left[..left.len() - suffix]
            .iter()
            .map(|part| (*part).to_owned())
            .collect();
        let right = right[..right.len() - suffix]
            .iter()
            .map(|part| (*part).to_owned())
            .collect();
        Some((self.word(left), self.word(right)))
    }

    fn parts<'a>(&'a self, symbol: &'a str) -> Vec<&'a str> {
        self.words.get(symbol).map_or_else(
            || vec![symbol],
            |parts| parts.iter().map(String::as_str).collect(),
        )
    }

    fn word(&mut self, parts: Vec<String>) -> String {
        match parts.as_slice() {
            [] => self.intern(Vec::new()).to_string(),
            [part] => part.clone(),
            _ => {
                // An unresolved word remains outside linear arithmetic.
                let code = format!("(amber_word {})", parts.join(" "));
                self.words.entry(code.clone()).or_insert(parts);
                code
            }
        }
    }

    fn encode(&self, bytes: &[u8]) -> String {
        if self.byte_literals {
            encode(bytes)
        } else {
            encode_legacy(bytes)
        }
    }

    pub fn value(&self, name: &str, identity: &str) -> Option<String> {
        if !self.names.contains(name) {
            return None;
        }
        self.identity(identity)
    }

    pub(super) fn identity(&self, identity: &str) -> Option<String> {
        let number = identity.parse::<BigInt>().ok()?;
        if let Some(bytes) = usize::try_from(&number)
            .ok()
            .and_then(|index| self.bytes.get(index))
        {
            return Some(self.encode(bytes));
        }
        // Equality only constrains finitely many literal values. Assign every
        // other identity its own valid text, disjoint from all those literals.
        let mut candidate = format!("amber proof text {identity}:").into_bytes();
        while self.literals.contains_key(&candidate) {
            candidate.push(b':');
        }
        Some(self.encode(&candidate))
    }
}
