use serde_json::{Value as Json, json};
use std::fmt::Write;
use unicode_general_category::{GeneralCategory, get_general_category};

pub(crate) fn from_json(input: Json) -> crate::ir::Answer<Vec<u8>> {
    let hex = match input {
        Json::String(value) => return Ok(value.into_bytes()),
        Json::Object(mut fields) if fields.len() == 1 => match fields.remove("bytes") {
            Some(Json::String(hex)) => hex,
            _ => return Err("expected a String or a hexadecimal bytes object".into()),
        },
        _ => return Err("expected a String or a hexadecimal bytes object".into()),
    };
    let mut pairs = hex.as_bytes().chunks_exact(2);
    if !pairs.remainder().is_empty() {
        return Err("expected pairs of hexadecimal digits for String bytes".into());
    }
    pairs
        .by_ref()
        .map(|pair| {
            let mut part = pair;
            read_digits(&mut part, 2, 16)
                .map(|byte| byte as u8)
                .ok_or_else(|| "invalid hexadecimal digit in String bytes".into())
        })
        .collect()
}

pub(crate) fn to_json(bytes: &[u8]) -> Json {
    if let Ok(value) = str::from_utf8(bytes) {
        return Json::String(value.to_owned());
    }
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        hex.push(char::from(DIGITS[(byte >> 4) as usize]));
        hex.push(char::from(DIGITS[(byte & 15) as usize]));
    }
    json!({"bytes": hex})
}

pub fn unquote(bytes: &[u8]) -> Option<Vec<u8>> {
    let body = bytes.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    let mut output = Vec::with_capacity(body.len());
    let mut remaining = body;
    while let Some((&head, rest)) = remaining.split_first() {
        remaining = rest;
        match head {
            b'"' | b'\n' => return None,
            b'\\' => {
                let (&escape, rest) = remaining.split_first()?;
                remaining = rest;
                match escape {
                    b'a' => output.push(7),
                    b'b' => output.push(8),
                    b'f' => output.push(12),
                    b'n' => output.push(10),
                    b'r' => output.push(13),
                    b't' => output.push(9),
                    b'v' => output.push(11),
                    b'"' | b'\\' => output.push(escape),
                    b'0'..=b'7' => {
                        let tail = read_digits(&mut remaining, 2, 8)?;
                        output.push(u8::try_from(u32::from(escape - b'0') * 64 + tail).ok()?);
                    }
                    b'x' => output.push(read_digits(&mut remaining, 2, 16)? as u8),
                    b'u' | b'U' => {
                        let width = if escape == b'u' { 4 } else { 8 };
                        let scalar = char::from_u32(read_digits(&mut remaining, width, 16)?)?;
                        output.extend_from_slice(scalar.encode_utf8(&mut [0; 4]).as_bytes());
                    }
                    _ => return None,
                }
            }
            _ => output.push(head),
        }
    }
    Some(output)
}

fn read_digits(input: &mut &[u8], length: usize, base: u32) -> Option<u32> {
    let (digits, rest) = input.split_at_checked(length)?;
    *input = rest;
    digits.iter().try_fold(0, |value, &digit| {
        Some(value * base + char::from(digit).to_digit(base)?)
    })
}

fn printable(character: char) -> bool {
    use GeneralCategory::*;
    character == ' '
        || !matches!(
            get_general_category(character),
            Control
                | Format
                | Unassigned
                | PrivateUse
                | Surrogate
                | SpaceSeparator
                | LineSeparator
                | ParagraphSeparator
        )
}

pub fn quote(bytes: &[u8], ascii_only: bool) -> String {
    let mut result = String::with_capacity(bytes.len() + 2);
    result.push('"');
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            match character {
                '"' => result.push_str("\\\""),
                '\\' => result.push_str("\\\\"),
                '\x07' => result.push_str("\\a"),
                '\x08' => result.push_str("\\b"),
                '\x0c' => result.push_str("\\f"),
                '\n' => result.push_str("\\n"),
                '\r' => result.push_str("\\r"),
                '\t' => result.push_str("\\t"),
                '\x0b' => result.push_str("\\v"),
                character if printable(character) && (!ascii_only || character.is_ascii()) => {
                    result.push(character)
                }
                character if character < ' ' || character == '\x7f' => {
                    write!(result, "\\x{:02x}", character as u32).unwrap()
                }
                character if character <= '\u{ffff}' => {
                    write!(result, "\\u{:04x}", character as u32).unwrap()
                }
                character => write!(result, "\\U{:08x}", character as u32).unwrap(),
            }
        }
        for byte in chunk.invalid() {
            write!(result, "\\x{byte:02x}").unwrap();
        }
    }
    result.push('"');
    result
}
