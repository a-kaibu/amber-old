use crate::ir::Answer;
use num_bigint::BigInt;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

use super::{Expr, parse_term};

const BYTE_BODY: &str = "(ite (and (<= 0 amber_index) (< (* 2 amber_index) (str.len amber_bytes))) (+ (* 16 (- (str.to_code (str.at amber_bytes (* 2 amber_index))) 65)) (- (str.to_code (str.at amber_bytes (+ (* 2 amber_index) 1))) 65)) (- 1))";

pub(crate) fn byte_term(text: &str, index: &str) -> String {
    format!("(let ((amber_bytes {text}) (amber_index {index})) {BYTE_BODY})")
}

pub(in crate::proof) fn byte_arguments<'a, 'source>(
    term: &'a Expr<'source>,
) -> Option<(&'a Expr<'source>, &'a Expr<'source>)> {
    let ("let", [Expr::List(bindings), body]) = term.prefix().ok()? else {
        return None;
    };
    let [Expr::List(text), Expr::List(index)] = bindings.as_slice() else {
        return None;
    };
    let [Expr::Atom("amber_bytes"), text] = text.as_slice() else {
        return None;
    };
    let [Expr::Atom("amber_index"), index] = index.as_slice() else {
        return None;
    };
    (body == &parse_term(BYTE_BODY).expect("Amber byte extraction term")).then_some((text, index))
}

pub(in crate::proof) fn slice_arguments<'a, 'source>(
    term: &'a Expr<'source>,
) -> Option<(&'a Expr<'source>, &'a Expr<'source>, &'a Expr<'source>)> {
    let ("str.substr", [subject, offset, count]) = term.prefix().ok()? else {
        return None;
    };
    let ("*", [Expr::Atom("2"), first]) = offset.prefix().ok()? else {
        return None;
    };
    let ("*", [Expr::Atom("2"), count]) = count.prefix().ok()? else {
        return None;
    };
    let ("-", [last, repeated]) = count.prefix().ok()? else {
        return None;
    };
    (first == repeated).then_some((subject, first, last))
}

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
    lengths: BTreeMap<String, String>,
    observed_identities: BTreeSet<String>,
    reads: BTreeMap<(String, String), Read>,
    byte_literals: bool,
}

pub(super) struct Read {
    position: String,
    pub(super) byte: String,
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

    pub(super) fn intern(&mut self, bytes: Vec<u8>) -> usize {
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

    pub(super) fn parts<'a>(&'a self, symbol: &'a str) -> Vec<&'a str> {
        self.words.get(symbol).map_or_else(
            || vec![symbol],
            |parts| parts.iter().map(String::as_str).collect(),
        )
    }

    pub(super) fn literal_length(&self, symbol: &str) -> Option<usize> {
        Some(self.literal_bytes(symbol)?.len())
    }

    pub(super) fn literal_bytes(&self, symbol: &str) -> Option<&[u8]> {
        let index = symbol.parse::<usize>().ok()?;
        self.bytes.get(index).map(Vec::as_slice)
    }

    pub(super) fn read(&self, key: &(String, String)) -> Option<&Read> {
        self.reads.get(key)
    }

    pub(super) fn has_reads(&self) -> bool {
        !self.reads.is_empty()
    }

    pub(in crate::proof) fn byte_symbol(&self, name: &str) -> bool {
        self.reads.values().any(|read| read.byte == name)
    }

    pub(super) fn record_read(
        &mut self,
        key: (String, String),
        position: String,
        byte: String,
    ) -> Answer<()> {
        if self.reads.len() >= 64 {
            return Err("too many symbolic String byte reads".into());
        }
        self.reads.insert(key, Read { position, byte });
        Ok(())
    }

    pub(super) fn length_symbol(&mut self, text: &str, fresh: impl FnOnce() -> String) -> String {
        self.byte_literals = true;
        self.lengths
            .entry(text.to_owned())
            .or_insert_with(fresh)
            .clone()
    }

    pub(super) fn has_lengths(&self) -> bool {
        !self.lengths.is_empty()
    }

    pub(super) fn is_length(&self, symbol: &str) -> bool {
        self.lengths.values().any(|length| length == symbol)
    }

    pub(super) fn length_constraints(&mut self, used_symbols: &BTreeSet<&str>) -> Vec<String> {
        self.observed_identities.extend(
            self.lengths
                .keys()
                .filter(|text| used_symbols.contains(text.as_str()))
                .cloned(),
        );
        // A byte count needs no equality constraints when the proof does not
        // use the source's String identity.
        let mut constraints = self
            .lengths
            .values()
            .map(|length| format!("(<= 0 {length})"))
            .collect::<Vec<_>>();
        let empty = self.intern(Vec::new());
        let lengths = self
            .lengths
            .iter()
            .filter(|(text, _)| self.observed_identities.contains(*text))
            .collect::<Vec<_>>();
        for (index, (text, length)) in lengths.iter().enumerate() {
            constraints.push(format!("(=> (= {length} 0) (= {text} {empty}))"));
            for (identity, bytes) in self.bytes.iter().enumerate() {
                constraints.push(format!(
                    "(=> (= {text} {identity}) (= {length} {}))",
                    bytes.len()
                ));
            }
            for (other, other_length) in &lengths[..index] {
                constraints.push(format!(
                    "(=> (= {text} {other}) (= {length} {other_length}))"
                ));
            }
        }
        let reads = self.reads.iter().collect::<Vec<_>>();
        for (i, ((subject, index), read)) in reads.iter().enumerate() {
            if self.observed_identities.contains(subject) {
                for (identity, literal) in self.bytes.iter().enumerate() {
                    if let Ok(position) = read.position.parse::<usize>() {
                        if let Some(byte) = literal.get(position) {
                            constraints.push(format!(
                                "(=> (= {subject} {identity}) (= {} {byte}))",
                                read.byte
                            ));
                        }
                    } else if literal.len() <= 16 {
                        for (position, byte) in literal.iter().enumerate() {
                            constraints.push(format!("(=> (and (= {subject} {identity}) (= {index} {position})) (= {} {byte}))", read.byte));
                        }
                    }
                }
            }
            for ((other, other_index), earlier) in &reads[..i] {
                if index != other_index
                    && let (Ok(left), Ok(right)) = (
                        read.position.parse::<BigInt>(),
                        earlier.position.parse::<BigInt>(),
                    )
                    && left != right
                {
                    continue;
                }
                let condition = if subject == other {
                    format!("(= {index} {other_index})")
                } else if self.observed_identities.contains(subject)
                    && self.observed_identities.contains(other)
                {
                    format!("(and (= {subject} {other}) (= {index} {other_index}))")
                } else {
                    continue;
                };
                constraints.push(format!(
                    "(=> {condition} (= {} {}))",
                    read.byte, earlier.byte
                ));
            }
        }
        if !reads.is_empty() {
            self.constrain_complete_reads(&lengths, &mut constraints);
        }
        constraints
    }

    fn constrain_complete_reads(
        &self,
        lengths: &[(&String, &String)],
        constraints: &mut Vec<String>,
    ) {
        let mut positions = BTreeMap::<&str, BTreeMap<usize, &str>>::new();
        for ((subject, _), read) in &self.reads {
            if self.observed_identities.contains(subject)
                && let Ok(position) = read.position.parse::<usize>()
            {
                positions
                    .entry(subject)
                    .or_default()
                    .insert(position, &read.byte);
            }
        }
        let prefixes = lengths
            .iter()
            .filter_map(|&(name, length)| {
                let positions = positions.get(name.as_str())?;
                let bytes = (0..)
                    .map_while(|position| positions.get(&position).copied())
                    .collect::<Vec<_>>();
                (!bytes.is_empty()).then_some((name, length, bytes))
            })
            .collect::<Vec<_>>();
        // A complete sequence of byte reads determines a String's identity.
        for (i, (name, length, reads)) in prefixes.iter().enumerate() {
            for (identity, literal) in self.bytes.iter().enumerate() {
                let size = literal.len();
                if size == 0 || size > reads.len() {
                    continue;
                }
                let mut equal = format!("(= {length} {size})");
                for (read, byte) in reads.iter().zip(literal) {
                    write!(equal, " (= {read} {byte})").expect("writing to String");
                }
                constraints.push(format!("(=> (and {equal}) (= {name} {identity}))"));
            }
            for (other, other_length, earlier) in &prefixes[..i] {
                let mut equal = String::new();
                for (position, (read, previous)) in reads.iter().zip(earlier).enumerate() {
                    let size = position + 1;
                    write!(equal, " (= {read} {previous})").expect("writing to String");
                    constraints.push(format!(
                        "(=> (and (= {length} {size}) (= {other_length} {size}){equal}) (= {name} {other}))"
                    ));
                }
            }
        }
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

    pub(in crate::proof) fn resolve<'a>(
        &'a self,
        witness: &BTreeMap<String, String>,
    ) -> Answer<Values<'a>> {
        let mut chosen = BTreeMap::<String, Vec<u8>>::new();
        let mut used = BTreeSet::new();
        let mut lengths_only = BTreeMap::new();
        let mut remaining = 1024 * 1024usize;
        let lengths = self
            .lengths
            .iter()
            .map(|(term, size)| Ok((term.as_str(), model_size(witness, size)?)))
            .collect::<Answer<BTreeMap<_, _>>>()?;
        let mut fixed = BTreeMap::<&str, BTreeMap<usize, u8>>::new();
        for ((subject, _), read) in &self.reads {
            let position = witness.get(&read.position).unwrap_or(&read.position);
            let Ok(position) = position.parse::<usize>() else {
                continue;
            };
            if position >= lengths[subject.as_str()] {
                continue;
            }
            let key = self.model_key(witness, subject)?;
            let byte = witness
                .get(&read.byte)
                .and_then(|byte| byte.parse::<u8>().ok())
                .ok_or("invalid String byte in proof model")?;
            if fixed
                .entry(key)
                .or_default()
                .insert(position, byte)
                .is_some_and(|previous| previous != byte)
            {
                return Err("inconsistent String bytes in proof model".into());
            }
        }
        for (term, length) in lengths {
            let key = self.model_key(witness, term)?;
            let positions = fixed.get(key);
            let observed = self.observed_identities.contains(term);
            if observed {
                if let Some(bytes) = self
                    .literal_bytes(key)
                    .or_else(|| chosen.get(key).map(Vec::as_slice))
                {
                    if bytes.len() != length
                        || positions.is_some_and(|positions| {
                            positions
                                .iter()
                                .any(|(&i, &byte)| bytes.get(i) != Some(&byte))
                        })
                    {
                        return Err("inconsistent concrete String in proof model".into());
                    }
                    continue;
                }
            }
            remaining = remaining
                .checked_sub(length)
                .ok_or("String proof model exceeds the byte limit")?;
            let mut candidate = vec![b' '; length];
            if let Some(positions) = positions {
                for (&position, &byte) in positions {
                    *candidate
                        .get_mut(position)
                        .ok_or("inconsistent String lengths in proof model")? = byte;
                }
            }
            if !observed {
                lengths_only.insert(term.to_owned(), candidate);
                continue;
            }
            let conflicts =
                |bytes: &[u8]| self.literals.contains_key(bytes) || used.contains(bytes);
            if conflicts(&candidate) {
                for (i, digit) in candidate.iter_mut().enumerate() {
                    if !positions.is_some_and(|positions| positions.contains_key(&i)) {
                        *digit = 0;
                    }
                }
            }
            while conflicts(&candidate) {
                let mut digits = candidate
                    .iter_mut()
                    .enumerate()
                    .rev()
                    .filter_map(|(i, digit)| {
                        (!positions.is_some_and(|positions| positions.contains_key(&i)))
                            .then_some(digit)
                    });
                loop {
                    let digit = digits
                        .next()
                        .ok_or("cannot realize String lengths in proof model")?;
                    if *digit != u8::MAX {
                        *digit += 1;
                        break;
                    }
                    *digit = 0;
                }
            }
            used.insert(candidate.clone());
            chosen.insert(key.to_owned(), candidate);
        }
        Ok(Values {
            model: self,
            chosen,
            used,
            lengths_only,
        })
    }

    fn model_key<'a>(
        &self,
        witness: &'a BTreeMap<String, String>,
        symbol: &'a str,
    ) -> Answer<&'a str> {
        if self.observed_identities.contains(symbol) {
            witness
                .get(symbol)
                .map(String::as_str)
                .ok_or_else(|| "missing String identity in proof model".into())
        } else {
            Ok(symbol)
        }
    }
}

fn model_size(witness: &BTreeMap<String, String>, symbol: &str) -> Answer<usize> {
    witness
        .get(symbol)
        .and_then(|size| size.parse::<usize>().ok())
        .filter(|&size| size <= 1024 * 1024)
        .ok_or_else(|| "String proof model exceeds the byte limit".into())
}

pub(in crate::proof) struct Values<'a> {
    model: &'a Model,
    chosen: BTreeMap<String, Vec<u8>>,
    used: BTreeSet<Vec<u8>>,
    lengths_only: BTreeMap<String, Vec<u8>>,
}

impl Values<'_> {
    pub fn value(&self, name: &str, identity: &str) -> Option<String> {
        self.model
            .names
            .contains(name)
            .then(|| self.identity(name, identity))
            .flatten()
    }

    pub(super) fn identity(&self, symbol: &str, identity: &str) -> Option<String> {
        if let Some(bytes) = self.lengths_only.get(symbol) {
            return Some(self.model.encode(bytes));
        }
        let number = identity.parse::<BigInt>().ok()?;
        if let Some(bytes) = usize::try_from(&number)
            .ok()
            .and_then(|index| self.model.bytes.get(index))
        {
            return Some(self.model.encode(bytes));
        }
        if let Some(bytes) = self.chosen.get(identity) {
            return Some(self.model.encode(bytes));
        }
        // Equality only constrains finitely many literal values. Assign every
        // other identity its own valid text, disjoint from all those literals.
        let mut candidate = format!("amber proof text {identity}:").into_bytes();
        while self.model.literals.contains_key(&candidate) || self.used.contains(&candidate) {
            candidate.push(b':');
        }
        Some(self.model.encode(&candidate))
    }
}
