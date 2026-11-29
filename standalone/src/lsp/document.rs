use crate::filesystem::containing_directory;
use crate::ir::{Answer, Program};
use crate::project::{self, SourceFile};
use crate::read;
use crate::value::Solver;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::{Path, PathBuf};

pub(super) struct Document {
    pub path: PathBuf,
    pub text: String,
    pub version: i64,
}

pub(super) type Documents = BTreeMap<String, Document>;

pub(super) struct Snapshot {
    pub source: Vec<u8>,
    pub files: Vec<SourceFile>,
    pub tests: bool,
}

#[derive(Default)]
pub(super) struct SymbolCache {
    last: Option<(Vec<u8>, Option<Api>)>,
}

impl SymbolCache {
    pub fn get(
        &mut self,
        compiler: &Program,
        source: &[u8],
        solve: &mut Solver<'_>,
    ) -> Option<&Api> {
        if self.last.as_ref().is_none_or(|(bytes, _)| bytes != source) {
            let report = compiler
                .text_entry("a_semantic_api", &[source, b""], solve)
                .ok()
                .and_then(|report| serde_json::from_slice(&report).ok());
            self.last = Some((source.to_vec(), report));
        }
        self.last.as_ref()?.1.as_ref()
    }
}

pub(super) fn context(path: &Path) -> PathBuf {
    let parent = containing_directory(path);
    if parent.join("policy.json").is_file() {
        return parent.to_owned();
    }
    project::test_owner(path).unwrap_or_else(|| path.to_owned())
}

impl Snapshot {
    pub fn read(document: &Document, open: &Documents) -> Answer<Self> {
        let path = context(&document.path);
        let mut files = BTreeMap::new();
        let mut virtual_files = Vec::new();
        let mut tests = false;
        for other in open.values().filter(|other| context(&other.path) == path) {
            files.insert(other.path.as_path(), other.text.as_bytes());
            tests |= project::is_test(&other.path);
            if !other.path.exists() {
                virtual_files.push(other.path.clone());
            }
        }
        let (source, files) = project::pack_mapped(&path, tests, &virtual_files, &|path| {
            files
                .get(path)
                .map_or_else(|| read(path), |text| Ok(text.to_vec()))
        })?;
        Ok(Self {
            source,
            files,
            tests,
        })
    }

    pub fn position(&self, byte: usize) -> Option<(&Path, TextRange)> {
        let location = self
            .files
            .iter()
            .find(|file| byte >= file.range.start && byte <= file.range.end)?;
        let text = self.text(location);
        let start = text.floor_char_boundary(byte - location.range.start);
        let end = match token_at(text, start) {
            Some((span, _)) if span.start == start => span.end,
            _ => start + text[start..].chars().next().map_or(0, char::len_utf8),
        };
        Some((
            &location.path,
            text_range(text, start..end, location.bom_bytes),
        ))
    }

    fn text(&self, file: &SourceFile) -> &str {
        // Every mapped file has passed checked_source.
        str::from_utf8(&self.source[file.range.clone()]).expect("checked UTF-8")
    }

    fn module_files<'a>(
        &'a self,
        api: &'a Api,
    ) -> impl Iterator<Item = (&'a Module, &'a SourceFile)> {
        api.modules.iter().zip(
            self.files
                .iter()
                .filter(|file| !project::is_test(&file.path)),
        )
    }

    fn declaration<'a>(&'a self, api: &'a Api, symbol: &Symbol) -> Option<&'a SourceFile> {
        self.module_files(api)
            .find(|(module, _)| module.name == symbol.module)
            .map(|(_, file)| file)
    }

    fn location(&self, symbol: &Symbol, file: &SourceFile) -> Option<Json> {
        let [start, end] = symbol.name_bytes;
        let text = self.text(file);
        if start > end || end > text.len() {
            // Declarations in test sources are outside the owning implementation.
            return None;
        }
        Some(json!({
            "uri": uri(&file.path)?,
            "range": text_range(text, start..end, file.bom_bytes),
        }))
    }

    pub fn outline(&self, api: &Api, document: &Document) -> Json {
        let Some((owner, file)) = self
            .module_files(api)
            .find(|(_, file)| file.path == document.path)
        else {
            return json!([]);
        };
        let symbols = api
            .symbols
            .iter()
            .filter(|symbol| symbol.module == owner.name)
            .filter_map(|symbol| {
                Some(json!({
                    "name": symbol.name.rsplit('.').next()?,
                    "kind": symbol.lsp_kind()?,
                    "location": self.location(symbol, file)?,
                }))
            })
            .collect::<Vec<_>>();
        json!(symbols)
    }

    pub fn symbol(
        &self,
        api: &Api,
        document: &Document,
        position: Position,
        definition: bool,
    ) -> Option<Json> {
        let offset = byte_at(&document.text, position)?;
        let (selection, word) = token_at(&document.text, offset)?;
        let owner = project::test_owner(&document.path);
        let current = owner.as_deref().unwrap_or(&document.path);
        let module = self
            .module_files(api)
            .find(|(_, file)| file.path == current)
            .map(|(module, _)| module.name.as_str());
        let name = if word.contains('.') || !self.source.starts_with(&[30]) {
            word.to_owned()
        } else {
            format!("{}.{word}", module?)
        };
        let symbol = api.symbols.iter().find(|symbol| symbol.name == name)?;
        if symbol.public == Some(false) && module != Some(symbol.module.as_str()) {
            return None;
        }
        let declaration = self.declaration(api, symbol);
        let [start, _] = symbol.name_bytes;
        let is_declaration = declaration.is_some_and(|file| {
            file.path == document.path && selection.start == start + file.bom_bytes
        });
        let following = document.text[selection.end..].trim_start();
        if !is_declaration
            && !word.contains('.')
            && !following.starts_with('(')
            && !following.starts_with("::<")
        {
            return None;
        }
        if definition {
            return self.location(symbol, declaration?);
        }
        Some(json!({
            "contents": {"kind": "plaintext", "value": symbol.hover()},
            "range": text_range(&document.text, selection, 0),
        }))
    }
}

#[derive(Deserialize)]
pub(super) struct Api {
    modules: Vec<Module>,
    symbols: Vec<Symbol>,
}

#[derive(Deserialize)]
struct Module {
    name: String,
}

#[derive(Deserialize)]
struct Symbol {
    name: String,
    module: String,
    kind: String,
    name_bytes: [usize; 2],
    definition: Option<String>,
    public: Option<bool>,
    #[serde(default)]
    parameters: Vec<Parameter>,
    returns: Option<String>,
    #[serde(default)]
    effects: Vec<String>,
    requires: Option<String>,
    ensures: Option<String>,
}

#[derive(Deserialize)]
struct Parameter {
    name: String,
    #[serde(rename = "type")]
    kind: String,
}

impl Symbol {
    fn lsp_kind(&self) -> Option<u8> {
        match self.kind.as_str() {
            "function" | "extern_go" => Some(12),
            "enum" | "linear_enum" => Some(10),
            "protocol" => Some(11),
            "refinement" => Some(23),
            _ => None,
        }
    }

    fn hover(&self) -> String {
        if let Some(definition) = &self.definition {
            return definition.trim_end().to_owned();
        }
        let arguments = self
            .parameters
            .iter()
            .map(|parameter| format!("{}: {}", parameter.name, parameter.kind))
            .collect::<Vec<_>>();
        let foreign = if self.kind == "extern_go" {
            "extern go checked "
        } else {
            ""
        };
        let mut signature = format!(
            "{foreign}fn {}({}) -> {} effects {{{}}}",
            self.name,
            arguments.join(", "),
            self.returns.as_deref().unwrap_or(""),
            self.effects.join(", ")
        );
        for (clause, formula) in [("requires", &self.requires), ("ensures", &self.ensures)] {
            if let Some(formula) = formula.as_deref().filter(|formula| *formula != "true") {
                signature.push_str(&format!("\n{clause} {formula}"));
            }
        }
        signature
    }
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
pub(super) struct Position {
    line: usize,
    character: usize,
}

#[derive(Default, Serialize)]
pub(super) struct TextRange {
    start: Position,
    end: Position,
}

impl TextRange {
    pub fn whole(text: &str) -> Self {
        text_range(text, 0..text.len(), 0)
    }
}

fn text_range(text: &str, bytes: Range<usize>, bom: usize) -> TextRange {
    TextRange {
        start: position_at(text, bytes.start, bom != 0),
        end: position_at(text, bytes.end, bom != 0),
    }
}

fn line_bounds(text: &str) -> (usize, usize) {
    let end = text.find(['\r', '\n']).unwrap_or(text.len());
    let width = match &text.as_bytes()[end..] {
        [b'\r', b'\n', ..] => 2,
        [b'\r' | b'\n', ..] => 1,
        _ => 0,
    };
    (end, end + width)
}

fn position_at(text: &str, byte: usize, bom: bool) -> Position {
    let mut line = 0;
    let mut remaining = text;
    let mut byte = byte.min(text.len());
    loop {
        let (end, next) = line_bounds(remaining);
        if next == end || byte < next {
            let column = remaining.floor_char_boundary(byte.min(end));
            let first_line_bom = usize::from(bom && line == 0);
            return Position {
                line,
                character: remaining[..column].encode_utf16().count() + first_line_bom,
            };
        }
        byte -= next;
        remaining = &remaining[next..];
        line += 1;
    }
}

fn byte_at(text: &str, position: Position) -> Option<usize> {
    let mut remaining = text;
    for _ in 0..position.line {
        let (end, next) = line_bounds(remaining);
        if end == next {
            return None;
        }
        remaining = &remaining[next..];
    }
    let base = text.len() - remaining.len();
    let (end, _) = line_bounds(remaining);
    let mut column = 0;
    for (offset, character) in remaining[..end].char_indices() {
        if column == position.character {
            return Some(base + offset);
        }
        column += character.len_utf16();
        if column > position.character {
            return None;
        }
    }
    Some(base + end)
}

fn token_at(text: &str, byte: usize) -> Option<(Range<usize>, &str)> {
    let beginning = text[..byte]
        .rfind(['\r', '\n'])
        .map_or(0, |index| index + 1);
    let end = beginning + line_bounds(&text[beginning..]).0;
    let mut offset = beginning;
    let bytes = text.as_bytes();
    while offset < end && offset <= byte {
        match bytes[offset] {
            b'/' if bytes.get(offset + 1) == Some(&b'/') => break,
            b'"' => {
                offset += 1;
                while offset < end {
                    let value = bytes[offset];
                    offset += if value == b'\\' { 2 } else { 1 };
                    if value == b'"' {
                        break;
                    }
                }
            }
            value if value.is_ascii_alphabetic() || value == b'_' => {
                let start = offset;
                while offset < end
                    && (bytes[offset].is_ascii_alphanumeric()
                        || matches!(bytes[offset], b'_' | b'.'))
                {
                    offset += 1;
                }
                if byte <= offset {
                    return Some((start..offset, &text[start..offset]));
                }
            }
            _ => offset += 1,
        }
    }
    None
}

pub(super) fn uri_path(uri: &str) -> Option<PathBuf> {
    let path = uri.strip_prefix("file://")?;
    let path = path.strip_prefix("localhost").unwrap_or(path);
    if !path.starts_with('/') {
        return None;
    }
    let mut decoded = Vec::new();
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push((high * 16 + low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    if decoded.contains(&0) {
        return None;
    }
    let path = str::from_utf8(&decoded).ok()?;
    let path = if cfg!(windows) && decoded.get(2) == Some(&b':') {
        &path[1..]
    } else {
        path
    };
    let path = PathBuf::from(path);
    if path.is_absolute() && path.extension().is_some_and(|kind| kind == "amber") {
        Some(path)
    } else {
        None
    }
}

fn uri(path: &Path) -> Option<String> {
    let path = path.to_str()?;
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    };
    let mut url = String::from("file://");
    if !path.starts_with('/') {
        url.push('/');
    }
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b':' | b'/') {
            url.push(byte.into());
        } else {
            use std::fmt::Write;
            write!(url, "%{byte:02X}").unwrap();
        }
    }
    Some(url)
}
