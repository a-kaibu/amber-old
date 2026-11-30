use crate::format::{self, Token};
use crate::ir::Answer;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Serialize)]
pub struct Finding {
    pub path: PathBuf,
    pub byte: usize,
    pub line: usize,
    pub column: usize,
    pub code: &'static str,
    pub message: String,
}

pub fn inspect(
    path: &Path,
    source: &str,
    bom_bytes: usize,
    output: &mut Vec<Finding>,
) -> Answer<()> {
    let formatted = format::text(source)?;
    let mut report = |byte, code, message| {
        let (line, column) = position(source, byte);
        output.push(Finding {
            path: path.to_owned(),
            byte: bom_bytes + byte,
            line,
            column,
            code,
            message,
        });
    };
    if formatted != source {
        let start = formatted
            .bytes()
            .zip(source.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        report(start, "L_FORMAT", "source differs from amber fmt".into());
    }
    for token in unused_locals(&format::tokens(source, 0)?) {
        report(
            token.start,
            "L_UNUSED_LOCAL",
            format!("local {:?} is unused", token.text),
        );
    }
    Ok(())
}

fn position(source: &str, byte: usize) -> (usize, usize) {
    let (mut line, mut column) = (1, 1);
    let mut characters = source.char_indices().peekable();
    while let Some((offset, character)) = characters.next() {
        if offset >= byte {
            break;
        }
        match character {
            '\r' if matches!(characters.peek(), Some((_, '\n'))) => {}
            '\r' | '\n' => {
                line += 1;
                column = 1;
            }
            _ => column += 1,
        }
    }
    (line, column)
}

fn unused_locals<'a>(tokens: &'a [Token<'a>]) -> Vec<&'a Token<'a>> {
    let mut positions = BTreeMap::<&str, Vec<usize>>::new();
    let mut closing = vec![tokens.len(); tokens.len()];
    let mut scopes = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token.text {
            "{" => scopes.push(index),
            "}" => {
                if let Some(open) = scopes.pop() {
                    closing[open] = index;
                }
            }
            name if name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) => {
                positions.entry(name).or_default().push(index);
            }
            _ => {}
        }
    }
    let mut findings = Vec::new();
    scopes.clear();
    for (index, token) in tokens.iter().enumerate() {
        match token.text {
            "{" => scopes.push(closing[index]),
            "}" => {
                scopes.pop();
            }
            "let" => {
                let name_index = index + 1;
                let Some(name) = tokens.get(name_index) else {
                    continue;
                };
                let Some(occurrences) = positions.get(name.text) else {
                    continue;
                };
                let end = scopes.last().copied().unwrap_or(tokens.len());
                let next = occurrences.partition_point(|&index| index <= name_index);
                // A possible reference in the remainder of this scope is enough to suppress the lint.
                if occurrences.get(next).is_none_or(|&index| index >= end) {
                    findings.push(name);
                }
            }
            _ => {}
        }
    }
    findings
}
