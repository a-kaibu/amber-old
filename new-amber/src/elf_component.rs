use crate::{
    common::{Answer, Role, Stage, require},
    native, source,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const ELF_HEADER: usize = 64;
const PROGRAM_HEADER: usize = 56;
const SECTION_HEADER: usize = 64;
const SYMBOL_SIZE: usize = 24;
const PAGE: usize = 4096;
const AR_HEADER: usize = 60;
const SHARED_ORIGIN: usize = ELF_HEADER + 4 * PROGRAM_HEADER;
const MAGIC: &[u8] = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0";
pub const TEXT_NAME: &str = ".amber.up";
const EXPORTS: [(Role, &str); 4] = [
    (Role::UpRequirements, "amber_up_requirements"),
    (Role::UpInit, "amber_up_init"),
    (Role::UpStep, "amber_up_step"),
    (Role::UpReset, "amber_up_reset"),
];

pub type Spans = BTreeMap<Role, (usize, usize)>;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    Shared,
    Static,
}

impl Format {
    pub const ALL: [Self; 2] = [Self::Shared, Self::Static];

    pub fn parse(name: &str) -> Answer<Self> {
        match name {
            "shared" => Ok(Self::Shared),
            "static" => Ok(Self::Static),
            _ => Err("library format must be shared or static".into()),
        }
    }

    pub fn loader(self) -> &'static str {
        match self {
            Self::Shared => "elf64-dyn-pic-v1",
            Self::Static => "elf64-ar-pic-v1",
        }
    }

    fn origin(self) -> usize {
        match self {
            Self::Shared => SHARED_ORIGIN,
            Self::Static => archive_object_start() + ELF_HEADER,
        }
    }
}

fn u16out(out: &mut Vec<u8>, value: u16) {
    out.extend(value.to_le_bytes());
}

fn u32out(out: &mut Vec<u8>, value: u32) {
    out.extend(value.to_le_bytes());
}

fn u64out(out: &mut Vec<u8>, value: usize) {
    out.extend((value as u64).to_le_bytes());
}

fn align(out: &mut Vec<u8>, alignment: usize) {
    out.resize(out.len().next_multiple_of(alignment), 0);
}

fn string(table: &mut Vec<u8>, value: &str) -> usize {
    let start = table.len();
    table.extend(value.as_bytes());
    table.push(0);
    start
}

fn elf_header(kind: u16, phnum: u16, shoff: usize, shnum: u16, shstr: u16) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    for value in [kind, 62] {
        u16out(&mut bytes, value);
    }
    u32out(&mut bytes, 1);
    u64out(&mut bytes, 0); // No process entry point.
    u64out(&mut bytes, if phnum == 0 { 0 } else { ELF_HEADER });
    u64out(&mut bytes, shoff);
    u32out(&mut bytes, 0);
    for value in [
        ELF_HEADER as u16,
        if phnum == 0 { 0 } else { PROGRAM_HEADER as u16 },
        phnum,
        SECTION_HEADER as u16,
        shnum,
        shstr,
    ] {
        u16out(&mut bytes, value);
    }
    bytes
}

fn segment(
    bytes: &mut Vec<u8>,
    kind: u32,
    flags: u32,
    off: usize,
    length: usize,
    alignment: usize,
) {
    u32out(bytes, kind);
    u32out(bytes, flags);
    for value in [off, off, off, length, length, alignment] {
        u64out(bytes, value);
    }
}

struct Section {
    name: &'static str,
    kind: u32,
    flags: usize,
    address: usize,
    off: usize,
    length: usize,
    link: u32,
    info: u32,
    alignment: usize,
    entry: usize,
}

impl Section {
    fn data(name: &'static str, kind: u32, off: usize, length: usize) -> Self {
        Self {
            name,
            kind,
            off,
            length,
            flags: 0,
            address: 0,
            link: 0,
            info: 0,
            alignment: 1,
            entry: 0,
        }
    }

    fn emit(&self, bytes: &mut Vec<u8>, name: usize) {
        u32out(bytes, name as u32);
        u32out(bytes, self.kind);
        for value in [self.flags, self.address, self.off, self.length] {
            u64out(bytes, value);
        }
        u32out(bytes, self.link);
        u32out(bytes, self.info);
        u64out(bytes, self.alignment);
        u64out(bytes, self.entry);
    }
}

fn sections(bytes: &mut Vec<u8>, sections: &[Section]) -> usize {
    let mut names = vec![0];
    let indices: Vec<_> = sections
        .iter()
        .map(|section| string(&mut names, section.name))
        .collect();
    let shstr = string(&mut names, ".shstrtab");
    let off = bytes.len();
    bytes.extend(&names);
    align(bytes, 8);
    let shoff = bytes.len();
    bytes.extend([0; SECTION_HEADER]);
    for (section, name) in sections.iter().zip(indices) {
        section.emit(bytes, name);
    }
    Section::data(".shstrtab", 3, off, names.len()).emit(bytes, shstr);
    shoff
}

fn symbols(spans: &Spans, shift: usize) -> (Vec<u8>, Vec<u8>) {
    let mut names = vec![0];
    let mut symbols = vec![0; SYMBOL_SIZE];
    for (role, name) in EXPORTS {
        let (start, end) = spans[&role];
        u32out(&mut symbols, string(&mut names, name) as u32);
        symbols.extend([0x12, 0]); // STB_GLOBAL | STT_FUNC, STV_DEFAULT.
        u16out(&mut symbols, 1); // .amber.up
        u64out(&mut symbols, start - shift);
        u64out(&mut symbols, end - start);
    }
    (symbols, names)
}

fn shared(text: &[u8], spans: &Spans) -> Vec<u8> {
    let mut bytes = vec![0; SHARED_ORIGIN];
    bytes.extend(text);
    let (symbols, mut names) = symbols(spans, 0);
    let soname = string(&mut names, "libamber_up.so");
    let strtab = bytes.len();
    bytes.extend(&names);
    align(&mut bytes, 8);
    let symtab = bytes.len();
    bytes.extend(&symbols);
    let hash = bytes.len();
    // One bucket chains the four exported symbol indices.
    for word in [1, 5, 1, 0, 2, 3, 4, 0] {
        u32out(&mut bytes, word);
    }
    let rx_len = bytes.len();
    align(&mut bytes, PAGE);
    let dynamic = bytes.len();
    for (tag, value) in [
        (4, hash),
        (5, strtab),
        (6, symtab),
        (10, names.len()),
        (11, SYMBOL_SIZE),
        (14, soname),
        (0, 0),
    ] {
        u64out(&mut bytes, tag);
        u64out(&mut bytes, value);
    }
    let dyn_len = bytes.len() - dynamic;
    let table = [
        Section {
            flags: 6,
            address: SHARED_ORIGIN,
            alignment: 16,
            ..Section::data(TEXT_NAME, 1, SHARED_ORIGIN, text.len())
        },
        Section {
            flags: 2,
            address: strtab,
            ..Section::data(".dynstr", 3, strtab, names.len())
        },
        Section {
            flags: 2,
            address: symtab,
            link: 2,
            info: 1,
            alignment: 8,
            entry: SYMBOL_SIZE,
            ..Section::data(".dynsym", 11, symtab, symbols.len())
        },
        Section {
            flags: 2,
            address: hash,
            link: 3,
            alignment: 4,
            entry: 4,
            ..Section::data(".hash", 5, hash, rx_len - hash)
        },
        Section {
            flags: 3,
            address: dynamic,
            link: 2,
            alignment: 8,
            entry: 16,
            ..Section::data(".dynamic", 6, dynamic, dyn_len)
        },
    ];
    let shoff = sections(&mut bytes, &table);
    let mut header = elf_header(3, 4, shoff, 7, 6);
    segment(&mut header, 1, 5, 0, rx_len, PAGE); // PT_LOAD R-X
    segment(&mut header, 1, 6, dynamic, dyn_len, PAGE); // PT_LOAD RW-
    segment(&mut header, 2, 6, dynamic, dyn_len, 8); // PT_DYNAMIC
    segment(&mut header, 0x6474_e551, 6, 0, 0, 16); // PT_GNU_STACK
    bytes[..SHARED_ORIGIN].copy_from_slice(&header);
    bytes
}

fn archive_symbol_size() -> usize {
    4 + 4 * EXPORTS.len()
        + EXPORTS
            .iter()
            .map(|(_, name)| name.len() + 1)
            .sum::<usize>()
}

fn archive_member_start() -> usize {
    8 + AR_HEADER + archive_symbol_size().next_multiple_of(2)
}

fn archive_object_start() -> usize {
    archive_member_start() + AR_HEADER
}

fn ar_member(bytes: &mut Vec<u8>, name: &str, body: &[u8]) {
    let header = format!(
        "{name:<16}{:<12}{:<6}{:<6}{:<8}{:<10}\x60\n",
        0,
        0,
        0,
        "100644",
        body.len()
    );
    bytes.extend(header.as_bytes());
    bytes.extend(body);
    if body.len() % 2 != 0 {
        bytes.push(b'\n');
    }
}

fn archive(text: &[u8], spans: &Spans) -> Vec<u8> {
    let mut object = vec![0; ELF_HEADER];
    object.extend(text);
    let (symbols, strings) = symbols(spans, Format::Static.origin());
    align(&mut object, 8);
    let symtab = object.len();
    object.extend(&symbols);
    let strtab = object.len();
    object.extend(&strings);
    let table = [
        Section {
            flags: 6,
            alignment: 16,
            ..Section::data(TEXT_NAME, 1, ELF_HEADER, text.len())
        },
        Section {
            link: 3,
            info: 1,
            alignment: 8,
            entry: SYMBOL_SIZE,
            ..Section::data(".symtab", 2, symtab, symbols.len())
        },
        Section::data(".strtab", 3, strtab, strings.len()),
        Section::data(".note.GNU-stack", 1, 0, 0),
    ];
    let shoff = sections(&mut object, &table);
    object[..ELF_HEADER].copy_from_slice(&elf_header(1, 0, shoff, 6, 5));

    let mut ar = b"!<arch>\n".to_vec();
    let mut index = (EXPORTS.len() as u32).to_be_bytes().to_vec();
    for _ in EXPORTS {
        index.extend((archive_member_start() as u32).to_be_bytes());
    }
    for (_, name) in EXPORTS {
        string(&mut index, name);
    }
    ar_member(&mut ar, "/", &index);
    ar_member(&mut ar, "amber_up.o/", &object);
    ar
}

fn wrap(format: Format, text: &[u8], spans: &Spans) -> Vec<u8> {
    match format {
        Format::Shared => shared(text, spans),
        Format::Static => archive(text, spans),
    }
}

pub fn link(package: &source::Package, format: Format) -> Answer<(Vec<u8>, Spans)> {
    require(
        package.stage == Stage::P2Stream,
        "component output requires the P2 stream profile",
    )?;
    let (text, spans) = native::link_text(package, format.origin(), false)?;
    Ok((wrap(format, &text, &spans), spans))
}

pub fn inspect(
    bytes: &[u8],
    spans: &Spans,
    stage: Stage,
    format: Format,
) -> Answer<BTreeMap<Role, native::Code>> {
    require(
        stage == Stage::P2Stream,
        "component layout requires the P2 stream profile",
    )?;
    let end = spans
        .get(&Role::UpReset)
        .ok_or("missing final component entry")?
        .1;
    let region = format.origin()..end;
    let text = bytes
        .get(region.clone())
        .ok_or("component text outside the file")?;
    let code = native::inspect_text(bytes, spans, stage, region, false)?;
    require(
        bytes == wrap(format, text, spans),
        "component ELF mappings, tables, exports or archive index are outside the expected profile",
    )?;
    Ok(code)
}
