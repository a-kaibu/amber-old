use crate::filesystem::{FileLock, atomic_write, containing_directory};
use crate::ir::Answer;
use crate::{checked_source, read};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

pub fn run(path: &Path, check: bool) -> Answer<bool> {
    let mut changes = Vec::<(PathBuf, Vec<u8>, Vec<u8>)>::new();
    for file in files(path)? {
        regular_file(&file)?;
        let before = read(&file)?;
        let source = str::from_utf8(&before)
            .map_err(|_| format!("{}: E_FORMAT: expected UTF-8 source", file.display()))?;
        let after = text(source)
            .map_err(|error| format!("{}: {error}", file.display()))?
            .into_bytes();
        if before != after {
            changes.push((file, before, after));
        }
    }
    let _locks = if check {
        Vec::new()
    } else {
        changes
            .iter()
            .map(|(file, _, _)| containing_directory(file))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(FileLock::project)
            .collect::<Answer<Vec<_>>>()?
    };
    for (file, before, after) in &changes {
        if !check {
            let permissions = regular_file(file)?.permissions();
            if read(file)? != *before {
                return Err(format!(
                    "{}: E_CONCURRENT: source changed during formatting",
                    file.display()
                ));
            }
            atomic_write(file, after, Some(permissions))?;
        }
        println!("{}", file.display());
    }
    Ok(!check || changes.is_empty())
}

fn files(path: &Path) -> Answer<Vec<PathBuf>> {
    if !metadata(path)?.is_dir() {
        return Ok(vec![path.to_owned()]);
    }
    let mut files = Vec::new();
    let mut directories = vec![path.to_owned()];
    while let Some(directory) = directories.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("{}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("{}: {error}", directory.display()))?;
            let path = entry.path();
            let kind = entry
                .file_type()
                .map_err(|error| format!("{}: {error}", path.display()))?;
            if kind.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with('.') && !matches!(name.as_ref(), "vendor" | "build" | "target")
                {
                    directories.push(path);
                }
            } else if kind.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "amber")
            {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

pub fn text(source: &str) -> Answer<String> {
    checked_source(source.as_bytes())?;
    let body = source.strip_prefix('\u{feff}').unwrap_or(source);
    let controls = parenthesize_controls(body)?;
    let mut formatted = String::new();
    if body.len() < source.len() {
        formatted.push('\u{feff}');
    }
    formatted.push_str(&format_source(&controls)?);
    Ok(formatted)
}

fn metadata(path: &Path) -> Answer<Metadata> {
    fs::symlink_metadata(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn regular_file(path: &Path) -> Answer<Metadata> {
    let metadata = metadata(path)?;
    if !metadata.is_file()
        || path
            .extension()
            .is_none_or(|extension| extension != "amber")
    {
        return Err(format!(
            "{}: E_FORMAT: expected a regular .amber file",
            path.display()
        ));
    }
    Ok(metadata)
}

fn format_source(source: &str) -> Answer<String> {
    let mut formatted = String::with_capacity(source.len());
    let mut remaining = source;
    let mut delimiters = Vec::new();
    while !remaining.is_empty() {
        let end = remaining.find(['\r', '\n']).unwrap_or(remaining.len());
        let newline = match &remaining.as_bytes()[end..] {
            [b'\r', b'\n', ..] => 2,
            [b'\r' | b'\n', ..] => 1,
            _ => 0,
        };
        let line = &remaining[..end];
        let body = line.trim_start_matches([' ', '\t']);
        let offset = source.len() - remaining.len() + line.len() - body.len();
        let body = body.trim_end_matches([' ', '\t']);
        let tokens = tokens(body, offset)?;
        let leading = tokens
            .iter()
            .take_while(|token| matches!(token.text, ")" | "}"))
            .count();
        let mut indent = delimiters.len().saturating_sub(leading);
        let keyword = tokens.first().map(|token| token.text);
        if indent == 0
            && matches!(
                keyword,
                Some("effects" | "decreases" | "requires" | "ensures")
            )
        {
            indent = 1;
        }
        for token in &tokens {
            match token.text {
                "(" => delimiters.push((")", token.start)),
                "{" => delimiters.push(("}", token.start)),
                ")" | "}"
                    if delimiters
                        .pop()
                        .is_none_or(|(closing, _)| closing != token.text) =>
                {
                    return Err(format!(
                        "E_FORMAT: unmatched delimiter at byte {}",
                        token.start
                    ));
                }
                _ => {}
            }
        }
        if !body.is_empty() {
            let length = indent
                .checked_mul(2)
                .and_then(|spaces| spaces.checked_add(body.len() + newline))
                .ok_or("E_FORMAT: indentation exceeds memory")?;
            formatted
                .try_reserve(length)
                .map_err(|error| format!("E_FORMAT: {error}"))?;
            formatted.extend(std::iter::repeat_n(' ', indent * 2));
            spacing(body, offset, &tokens, &mut formatted);
        }
        formatted.push_str(&remaining[end..end + newline]);
        remaining = &remaining[end + newline..];
    }
    if let Some((_, at)) = delimiters.last() {
        return Err(format!("E_FORMAT: unclosed delimiter at byte {at}"));
    }
    Ok(formatted)
}

pub(crate) struct Token<'a> {
    pub text: &'a str,
    pub start: usize,
}

fn compound(left: u8, right: u8) -> bool {
    matches!(
        (left, right),
        (b'-', b'>')
            | (b'=', b'>')
            | (b'=' | b'!' | b'<' | b'>', b'=')
            | (b'&', b'&')
            | (b'|', b'|')
            | (b'/', b'/')
    )
}

pub(crate) fn tokens(source: &str, offset: usize) -> Answer<Vec<Token<'_>>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut at = 0;
    while let Some(&first) = bytes.get(at) {
        if matches!(first, b' ' | b'\t' | b'\r' | b'\n') {
            at += 1;
            continue;
        }
        let start = at;
        at += 1;
        match first {
            b'/' if bytes.get(at) == Some(&b'/') => {
                at += source[at..].find(['\r', '\n']).unwrap_or(source.len() - at);
            }
            b'"' => at = string_end(bytes, at, offset + start)?,
            b'0'..=b'9' => {
                while bytes.get(at).is_some_and(u8::is_ascii_digit) {
                    at += 1;
                }
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                while bytes
                    .get(at)
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                {
                    at += 1;
                }
            }
            _ if bytes.get(at).is_some_and(|&next| compound(first, next)) => at += 1,
            _ => at = start + source[start..].chars().next().unwrap().len_utf8(),
        }
        tokens.push(Token {
            text: &source[start..at],
            start: offset + start,
        });
    }
    Ok(tokens)
}

fn string_end(bytes: &[u8], mut at: usize, start: usize) -> Answer<usize> {
    while let Some(&byte) = bytes.get(at) {
        match byte {
            b'"' => return Ok(at + 1),
            b'\r' | b'\n' => break,
            b'\\' => {
                if matches!(bytes.get(at + 1), Some(b'\r' | b'\n')) {
                    break;
                }
                at += 2;
            }
            _ => at += 1,
        }
    }
    Err(format!("E_FORMAT: unterminated string at byte {start}"))
}

fn parenthesize_controls(source: &str) -> Answer<Cow<'_, str>> {
    let tokens: Vec<_> = tokens(source, 0)?
        .into_iter()
        .filter(|token| !token.text.starts_with("//"))
        .collect();
    let pairs = delimiter_pairs(&tokens)?;
    let mut bodies = vec![None; tokens.len()];
    let mut insertions = Vec::new();
    for (index, keyword) in tokens.iter().enumerate().rev() {
        if !matches!(keyword.text, "if" | "match") {
            continue;
        }
        let first = index + 1;
        let Some(body) = control_body(&tokens, &pairs, &bodies, first) else {
            continue;
        };
        bodies[index] = Some(body);
        if body == first || (tokens[first].text == "(" && pairs[first] == body - 1) {
            continue;
        }
        let last = &tokens[body - 1];
        insertions.push((keyword.start + keyword.text.len(), " ("));
        insertions.push((last.start + last.text.len(), ")"));
    }
    if insertions.is_empty() {
        return Ok(Cow::Borrowed(source));
    }
    insertions.sort_unstable_by_key(|(at, _)| *at);
    let mut result = String::with_capacity(source.len());
    let mut next = 0;
    for (at, text) in insertions {
        result.push_str(&source[next..at]);
        result.push_str(text);
        next = at;
    }
    result.push_str(&source[next..]);
    Ok(Cow::Owned(result))
}

fn delimiter_pairs(tokens: &[Token<'_>]) -> Answer<Vec<usize>> {
    let mut pairs = vec![0; tokens.len()];
    let mut open = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        match token.text {
            "(" => open.push((index, ")")),
            "{" => open.push((index, "}")),
            ")" | "}" => {
                let (start, expected) = open
                    .pop()
                    .filter(|&(_, end)| end == token.text)
                    .ok_or_else(|| {
                        format!("E_FORMAT: unmatched delimiter at byte {}", token.start)
                    })?;
                debug_assert_eq!(expected, token.text);
                pairs[start] = index;
            }
            _ => {}
        }
    }
    if let Some((index, _)) = open.last() {
        return Err(format!(
            "E_FORMAT: unclosed delimiter at byte {}",
            tokens[*index].start
        ));
    }
    Ok(pairs)
}

fn control_body(
    tokens: &[Token<'_>],
    pairs: &[usize],
    bodies: &[Option<usize>],
    mut at: usize,
) -> Option<usize> {
    let after_block = |at: usize| (tokens.get(at)?.text == "{").then(|| pairs[at] + 1);
    let mut bindings = 0usize;
    while let Some(token) = tokens.get(at) {
        at = match token.text {
            "{" => return (bindings == 0).then_some(at),
            "(" => pairs[at] + 1,
            "match" => pairs[bodies[at]?] + 1,
            "if" => {
                let otherwise = pairs[bodies[at]?] + 1;
                if tokens.get(otherwise)?.text != "else" {
                    return None;
                }
                after_block(otherwise + 1)?
            }
            "parallel" => {
                let join = after_block(at + 1)?;
                if tokens.get(join)?.text != "and" {
                    return None;
                }
                after_block(join + 1)?
            }
            "let" => {
                bindings += 1;
                at + 1
            }
            ";" if bindings > 0 => {
                bindings -= 1;
                at + 1
            }
            ";" | "}" | ")" | "else" => return None,
            _ => at + 1,
        };
    }
    None
}

fn spacing(line: &str, offset: usize, tokens: &[Token<'_>], output: &mut String) {
    let mut before = "";
    let mut unary_left = false;
    for (index, right) in tokens.iter().enumerate() {
        if let Some(left) = index.checked_sub(1).and_then(|index| tokens.get(index)) {
            let gap = &line[left.start + left.text.len() - offset..right.start - offset];
            if right.text.starts_with("//") {
                output.push_str("  ");
            } else if matches!(left.text, "<" | ">") || matches!(right.text, "<" | ">") {
                // The same token represents comparisons and generic delimiters.
                if !gap.is_empty() {
                    output.push(' ');
                }
            } else if needs_space(before, left.text, right.text, unary_left) {
                output.push(' ');
            }
            before = left.text;
        }
        output.push_str(right.text);
        unary_left = right.text == "!"
            || (right.text == "-"
                && matches!(
                    before,
                    "" | "("
                        | "{"
                        | ","
                        | "="
                        | "=>"
                        | "return"
                        | "requires"
                        | "ensures"
                        | "+"
                        | "-"
                        | "*"
                        | "/"
                        | "%"
                        | "=="
                        | "!="
                        | "<"
                        | ">"
                        | "<="
                        | ">="
                        | "&&"
                        | "||"
                ));
    }
}

fn needs_space(before: &str, left: &str, right: &str, unary_left: bool) -> bool {
    if left.len() == 1 && compound(left.as_bytes()[0], right.as_bytes()[0]) {
        return true;
    }
    if matches!(right, ")" | "," | ";" | "." | ":")
        || matches!(left, "(" | "." | "?")
        || (before == ":" && left == ":")
        || (left == "{" && right == "}")
        || unary_left
    {
        return false;
    }
    right != "("
        || matches!(
            left,
            "if" | "else"
                | "return"
                | "assert"
                | "match"
                | "requires"
                | "ensures"
                | "decreases"
                | "$"
                | "{"
                | ","
                | ":"
                | "="
                | "=>"
                | "+"
                | "-"
                | "*"
                | "/"
                | "%"
                | "=="
                | "!="
                | "<="
                | ">="
                | "&&"
                | "||"
        )
}
