use crate::filesystem::{FileLock, atomic_write, containing_directory};
use crate::ir::Answer;
use crate::{checked_source, read};
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};

pub fn run(path: &Path, check: bool) -> Answer<bool> {
    let directory = metadata(path)?.is_dir();
    let _lock = (!check)
        .then(|| {
            FileLock::project(if directory {
                path
            } else {
                containing_directory(path)
            })
        })
        .transpose()?;
    let mut files = Vec::new();
    if directory {
        for entry in fs::read_dir(path).map_err(|error| format!("{}: {error}", path.display()))? {
            let entry = entry.map_err(|error| format!("{}: {error}", path.display()))?;
            let source = entry.path();
            if source
                .extension()
                .is_some_and(|extension| extension == "amber")
            {
                files.push(source);
            }
        }
        files.sort();
    } else {
        files.push(path.to_owned());
    }
    let mut changes = Vec::<(PathBuf, Vec<u8>, Vec<u8>)>::new();
    for file in files {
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

pub fn text(source: &str) -> Answer<String> {
    checked_source(source.as_bytes())?;
    if let Some(body) = source.strip_prefix('\u{feff}') {
        let mut formatted = String::from('\u{feff}');
        formatted.push_str(&format_source(body)?);
        Ok(formatted)
    } else {
        format_source(source)
    }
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
        let mut indent = delimiters.len();
        let leading = body
            .bytes()
            .take_while(|byte| matches!(byte, b')' | b'}' | b' ' | b'\t'));
        indent = indent.saturating_sub(leading.filter(|byte| matches!(byte, b')' | b'}')).count());
        let keyword = body
            .split(|character: char| !character.is_ascii_alphanumeric() && character != '_')
            .next();
        if indent == 0 && matches!(keyword, Some("effects" | "decreases" | "requires" | "ensures")) {
            indent = 1;
        }
        scan_line(body.as_bytes(), offset, &mut delimiters)?;
        if !body.is_empty() {
            let length = indent
                .checked_mul(4)
                .and_then(|spaces| spaces.checked_add(body.len() + newline))
                .ok_or("E_FORMAT: indentation exceeds memory")?;
            formatted
                .try_reserve(length)
                .map_err(|error| format!("E_FORMAT: {error}"))?;
            formatted.extend(std::iter::repeat_n(' ', indent * 4));
            formatted.push_str(body);
        }
        formatted.push_str(&remaining[end..end + newline]);
        remaining = &remaining[end + newline..];
    }
    if let Some((_, at)) = delimiters.last() {
        return Err(format!("E_FORMAT: unclosed delimiter at byte {at}"));
    }
    Ok(formatted)
}

fn scan_line(line: &[u8], offset: usize, delimiters: &mut Vec<(u8, usize)>) -> Answer<()> {
    let mut bytes = line.iter().copied().enumerate();
    while let Some((at, byte)) = bytes.next() {
        match byte {
            b'/' if line.get(at + 1) == Some(&b'/') => break,
            b'"' => loop {
                match bytes.next() {
                    Some((_, b'"')) => break,
                    Some((_, b'\\')) => {
                        bytes.next();
                    }
                    Some(_) => {}
                    None => {
                        return Err(format!(
                            "E_FORMAT: unterminated string at byte {}",
                            offset + at
                        ));
                    }
                }
            },
            b'(' | b'{' => delimiters.push((if byte == b'(' { b')' } else { b'}' }, offset + at)),
            b')' | b'}' if delimiters.pop().is_none_or(|(closing, _)| closing != byte) => {
                return Err(format!(
                    "E_FORMAT: unmatched delimiter at byte {}",
                    offset + at
                ));
            }
            _ => {}
        }
    }
    Ok(())
}
