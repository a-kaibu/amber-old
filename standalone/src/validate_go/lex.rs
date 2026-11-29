use crate::ir::Answer;
use unicode_general_category::{GeneralCategory, get_general_category};

pub(super) fn tokens(source: &str) -> Answer<Vec<&str>> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    if source.contains(['\0', '\u{feff}']) {
        return Err("E_GO_LAYOUT: invalid Go source character".into());
    }
    let mut rest = source;
    let mut result = Vec::new();
    let mut terminated = false;
    while let Some(first) = rest.chars().next() {
        if matches!(first, ' ' | '\t' | '\r' | '\n') {
            if first == '\n' && terminated {
                result.push(";");
                terminated = false;
            }
            rest = &rest[first.len_utf8()..];
            continue;
        }
        if rest.starts_with("//") {
            let end = rest.find('\n').unwrap_or(rest.len());
            let comment = rest[..end].trim_end_matches('\r');
            if comment.starts_with("//go:")
                || comment.starts_with("// +build")
                || comment.starts_with("//line ")
            {
                result.push(comment);
            }
            rest = &rest[end..];
            continue;
        }
        if let Some(comment) = rest.strip_prefix("/*") {
            let end = comment
                .find("*/")
                .ok_or("E_GO_LAYOUT: unclosed Go comment")?
                + 4;
            if rest.starts_with("/*line ") {
                result.push(&rest[..end]);
            }
            if rest[..end].contains('\n') && terminated {
                result.push(";");
                terminated = false;
            }
            rest = &rest[end..];
            continue;
        }
        let (end, inserts_semicolon) = if identifier_start(first) {
            let end = rest
                .char_indices()
                .find(|&(_, ch)| !identifier_part(ch))
                .map(|(at, _)| at)
                .unwrap_or(rest.len());
            let word = &rest[..end];
            (
                end,
                !keyword(word) || matches!(word, "break" | "continue" | "fallthrough" | "return"),
            )
        } else if first.is_ascii_digit() {
            let end = rest
                .bytes()
                .position(|byte| !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.'))
                .unwrap_or(rest.len());
            (end, true)
        } else if matches!(first, '"' | '\'' | '`') {
            (literal_end(rest, first)?, true)
        } else {
            let operator = operator(rest)
                .ok_or_else(|| format!("E_GO_LAYOUT: unsupported Go token {first:?}"))?;
            (
                operator.len(),
                matches!(operator, "++" | "--" | ")" | "]" | "}"),
            )
        };
        result.push(&rest[..end]);
        terminated = inserts_semicolon;
        rest = &rest[end..];
    }
    if terminated {
        result.push(";");
    }
    Ok(result)
}

pub(super) fn identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(identifier_start) && chars.all(identifier_part) && !keyword(name)
}

pub(super) fn string_literal(literal: &str) -> Answer<Vec<u8>> {
    if let Some(raw) = literal
        .strip_prefix('`')
        .and_then(|text| text.strip_suffix('`'))
    {
        return Ok(raw.bytes().filter(|byte| *byte != b'\r').collect());
    }
    crate::text::unquote(literal.as_bytes()).ok_or_else(|| "invalid Go String literal".into())
}

fn identifier_start(ch: char) -> bool {
    ch == '_'
        || matches!(
            get_general_category(ch),
            GeneralCategory::UppercaseLetter
                | GeneralCategory::LowercaseLetter
                | GeneralCategory::TitlecaseLetter
                | GeneralCategory::ModifierLetter
                | GeneralCategory::OtherLetter
        )
}

fn identifier_part(ch: char) -> bool {
    identifier_start(ch) || get_general_category(ch) == GeneralCategory::DecimalNumber
}

fn keyword(word: &str) -> bool {
    matches!(
        word,
        "break"
            | "case"
            | "chan"
            | "const"
            | "continue"
            | "default"
            | "defer"
            | "else"
            | "fallthrough"
            | "for"
            | "func"
            | "go"
            | "goto"
            | "if"
            | "import"
            | "interface"
            | "map"
            | "package"
            | "range"
            | "return"
            | "select"
            | "struct"
            | "switch"
            | "type"
            | "var"
    )
}

fn literal_end(source: &str, delimiter: char) -> Answer<usize> {
    let mut escaped = false;
    for (index, ch) in source.char_indices().skip(1) {
        if ch == '\n' && delimiter != '`' {
            break;
        }
        if escaped {
            escaped = false;
        } else if ch == delimiter {
            return Ok(index + 1);
        } else if ch == '\\' && delimiter != '`' {
            escaped = true;
        }
    }
    Err("E_GO_LAYOUT: unclosed Go literal".into())
}

fn operator(source: &str) -> Option<&str> {
    [
        "<<=", ">>=", "&^=", "...", "&&", "||", "<-", "++", "--", "==", "!=", "<=", ">=", ":=",
        "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<", ">>", "&^",
    ]
    .into_iter()
    .find(|operator| source.starts_with(operator))
    .or_else(|| {
        let first = source.as_bytes().first()?;
        b"+-*/%&|^<>=!()[]{}.,;:~"
            .contains(first)
            .then(|| &source[..1])
    })
}
