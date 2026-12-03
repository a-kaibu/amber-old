use crate::{
    common::{Answer, Role, Stage, require},
    metrics::{BuildTiming, Span},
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
pub const EXPORTS: [(Role, &str); 4] = [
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
    LinkedStatic,
}

impl Format {
    pub const ALL: [Self; 3] = [Self::Shared, Self::Static, Self::LinkedStatic];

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
            Self::LinkedStatic => "elf64-linked-static-rx-v1",
        }
    }

    fn origin(self) -> usize {
        match self {
            Self::Shared => SHARED_ORIGIN,
            Self::Static => archive_object_start() + ELF_HEADER,
            Self::LinkedStatic => unreachable!("linked executable defines its own text range"),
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
        Format::LinkedStatic => unreachable!("linked executable is emitted by the host linker"),
    }
}

pub fn link(package: &source::Package, format: Format) -> Answer<(Vec<u8>, Spans, BuildTiming)> {
    require(
        package.stage == Stage::P2Stream && format != Format::LinkedStatic,
        "component output requires the P2 stream profile",
    )?;
    let (text, spans, mut timing) = native::link_text(package, format.origin(), false)?;
    let measuring = Span::start();
    let bytes = wrap(format, &text, &spans);
    timing.link = timing.link.then(measuring.finish());
    Ok((bytes, spans, timing))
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
    if format == Format::LinkedStatic {
        return inspect_linked(bytes, spans, stage);
    }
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

#[derive(Clone, Copy)]
struct View<'a>(&'a [u8]);

impl<'a> View<'a> {
    fn slice(self, at: usize, size: usize) -> Answer<Self> {
        let end = at.checked_add(size).ok_or("ELF range overflow")?;
        self.0
            .get(at..end)
            .map(Self)
            .ok_or_else(|| "ELF table outside the file".into())
    }

    fn u16(self, at: usize) -> Answer<u16> {
        Ok(u16::from_le_bytes(self.slice(at, 2)?.0.try_into().unwrap()))
    }

    fn u32(self, at: usize) -> Answer<u32> {
        Ok(u32::from_le_bytes(self.slice(at, 4)?.0.try_into().unwrap()))
    }

    fn word(self, at: usize) -> Answer<usize> {
        let value = u64::from_le_bytes(self.slice(at, 8)?.0.try_into().unwrap());
        usize::try_from(value).map_err(|_| "ELF word too large for host".into())
    }

    fn c_string(self, at: usize) -> Answer<&'a [u8]> {
        let data = self.0.get(at..).ok_or("ELF string index outside table")?;
        let end = data
            .iter()
            .position(|byte| *byte == 0)
            .ok_or("unterminated ELF string")?;
        Ok(&data[..end])
    }
}

struct Linked<'a> {
    file: View<'a>,
    program: View<'a>,
    pcount: usize,
    sections: View<'a>,
    scount: usize,
    names: View<'a>,
}

struct Mapped {
    section: usize,
    off: usize,
    addr: usize,
    length: usize,
}

impl<'a> Linked<'a> {
    fn read(bytes: &'a [u8]) -> Answer<Self> {
        let file = View(bytes);
        require(
            file.slice(0, 7)?.0 == &MAGIC[..7]
                && matches!(file.slice(7, 1)?.0[0], 0 | 3)
                && file.slice(8, 8)?.0 == [0; 8]
                && file.u16(16)? == 2
                && file.u16(18)? == 62
                && file.u32(20)? == 1
                && file.u32(48)? == 0
                && file.u16(52)? as usize == ELF_HEADER
                && file.u16(54)? as usize == PROGRAM_HEADER
                && file.u16(58)? as usize == SECTION_HEADER,
            "linked artifact must be an x86-64 static ELF executable",
        )?;
        let pcount = file.u16(56)? as usize;
        let scount = file.u16(60)? as usize;
        let names_index = file.u16(62)? as usize;
        require(
            (1..=64).contains(&pcount)
                && (1..=4096).contains(&scount)
                && names_index > 0
                && names_index < scount,
            "unsupported ELF table count",
        )?;
        let program = file.slice(file.word(32)?, pcount * PROGRAM_HEADER)?;
        let sections = file.slice(file.word(40)?, scount * SECTION_HEADER)?;
        let names_section = sections.slice(names_index * SECTION_HEADER, SECTION_HEADER)?;
        require(names_section.u32(4)? == 3, "invalid section names table")?;
        let names = file.slice(names_section.word(24)?, names_section.word(32)?)?;
        Ok(Self {
            file,
            program,
            pcount,
            sections,
            scount,
            names,
        })
    }

    fn section(&self, index: usize) -> Answer<View<'a>> {
        require(index < self.scount, "ELF section index outside table")?;
        self.sections.slice(index * SECTION_HEADER, SECTION_HEADER)
    }

    fn locate(&self) -> Answer<Mapped> {
        let mut area = None;
        for index in 1..self.scount {
            let section = self.section(index)?;
            if self.names.c_string(section.u32(0)? as usize)? != TEXT_NAME.as_bytes() {
                continue;
            }
            require(
                area.is_none()
                    && section.u32(4)? == 1
                    && section.word(8)? == 6
                    && section.word(48)? >= 16,
                "invalid or duplicate linked component text section",
            )?;
            let off = section.word(24)?;
            let addr = section.word(16)?;
            let length = section.word(32)?;
            require(
                length > 0 && off % 16 == 0 && addr % 16 == 0 && addr.checked_add(length).is_some(),
                "invalid linked component extent",
            )?;
            self.file.slice(off, length)?;
            area = Some(Mapped {
                section: index,
                off,
                addr,
                length,
            });
        }
        let area = area.ok_or("missing retained .amber.up text section")?;
        self.check_mappings(&area)?;
        self.check_relocations(&area)?;
        Ok(area)
    }

    fn check_mappings(&self, area: &Mapped) -> Answer<()> {
        let end = area.addr + area.length;
        let start_page = area.addr & !(PAGE - 1);
        let end_page = end
            .checked_next_multiple_of(PAGE)
            .ok_or("component address overflow")?;
        let mut count = 0;
        for index in 0..self.pcount {
            let item = self.program.slice(index * PROGRAM_HEADER, PROGRAM_HEADER)?;
            match item.u32(0)? {
                2 | 3 => return Err(
                    "post-link component requires a host without ELF interpreter or dynamic table"
                        .into(),
                ),
                1 => {}
                _ => continue,
            }
            let flags = item.u32(4)?;
            let off = item.word(8)?;
            let addr = item.word(16)?;
            let file_len = item.word(32)?;
            let mem_len = item.word(40)?;
            let limit = addr.checked_add(mem_len).ok_or("load extent overflow")?;
            require(
                file_len <= mem_len && item.word(48)? == PAGE && off % PAGE == addr % PAGE,
                "unsupported linked load alignment or extent",
            )?;
            self.file.slice(off, file_len)?;
            let limit_page = limit
                .checked_next_multiple_of(PAGE)
                .ok_or("load page overflow")?;
            if mem_len == 0 || (addr & !(PAGE - 1)) >= end_page || limit_page <= start_page {
                continue;
            }
            require(
                flags == 5
                    && area.addr >= addr
                    && end <= addr + file_len
                    && area.off == off + (area.addr - addr),
                "linked component pages lack an exclusive RX file-backed mapping",
            )?;
            count += 1;
        }
        require(count == 1, "linked component mapping is missing or aliased")
    }

    fn check_relocations(&self, area: &Mapped) -> Answer<()> {
        let end = area.addr + area.length;
        for index in 1..self.scount {
            let section = self.section(index)?;
            match section.u32(4)? {
                4 => {}
                9 | 19 => return Err("unsupported post-link relocation format".into()),
                _ => continue,
            }
            require(
                section.u32(44)? as usize != area.section && section.word(56)? == 24,
                "relocation table refers to component text",
            )?;
            let data = self.file.slice(section.word(24)?, section.word(32)?)?;
            require(
                data.0.len() % 24 == 0,
                "truncated post-link relocation table",
            )?;
            for entry in data.0.chunks_exact(24) {
                let item = View(entry);
                let where_to = item.word(0)?;
                let info = item.word(8)?;
                if info == 0 {
                    continue;
                }
                // Fully static glibc may still resolve host IFUNCs during startup.
                // Their exact eight-byte destination and resolver must be outside
                // the component. The surrounding host implementation is trusted.
                let resolver = item.word(16)?;
                require(
                    info == 37
                        && where_to
                            .checked_add(8)
                            .is_some_and(|limit| limit <= area.addr || where_to >= end)
                        && !(area.addr..end).contains(&resolver),
                    "unsupported or component-targeting linked relocation",
                )?;
            }
        }
        Ok(())
    }

    fn check_exports(&self, area: &Mapped, spans: &Spans) -> Answer<()> {
        let mut found = [false; EXPORTS.len()];
        let mut symtab_count = 0;
        for index in 1..self.scount {
            let section = self.section(index)?;
            if section.u32(4)? != 2 {
                continue;
            }
            symtab_count += 1;
            require(
                section.word(56)? == SYMBOL_SIZE,
                "unsupported linked symbol size",
            )?;
            let strings = self.section(section.u32(40)? as usize)?;
            require(strings.u32(4)? == 3, "invalid linked symbol names")?;
            let strings = self.file.slice(strings.word(24)?, strings.word(32)?)?;
            let symbols = self.file.slice(section.word(24)?, section.word(32)?)?;
            require(
                symbols.0.len() % SYMBOL_SIZE == 0,
                "truncated linked symbol table",
            )?;
            for symbol in symbols.0.chunks_exact(SYMBOL_SIZE) {
                let symbol = View(symbol);
                let name = strings.c_string(symbol.u32(0)? as usize)?;
                let Some(i) = EXPORTS.iter().position(|(_, key)| key.as_bytes() == name) else {
                    continue;
                };
                let (start, end) = spans[&EXPORTS[i].0];
                require(
                    !found[i]
                        && symbol.slice(4, 2)?.0 == [0x12, 0]
                        && symbol.u16(6)? as usize == area.section
                        && symbol.word(8)? == area.addr + (start - area.off)
                        && symbol.word(16)? == end - start,
                    format!(
                        "linked C export has a different placement or ABI: {}",
                        EXPORTS[i].1
                    ),
                )?;
                found[i] = true;
            }
        }
        require(
            symtab_count == 1 && found.into_iter().all(|value| value),
            "missing linked component C exports",
        )
    }
}

pub fn attach_static(host: &[u8], archive_spans: &Spans, stage: Stage) -> Answer<Spans> {
    let linked = Linked::read(host)?;
    let area = linked.locate()?;
    let origin = Format::Static.origin();
    let mut spans = Spans::new();
    for (&role, &(lo, hi)) in archive_spans {
        let relocate = |pos: usize| {
            pos.checked_sub(origin)
                .filter(|offset| *offset <= area.length)
                .and_then(|offset| area.off.checked_add(offset))
                .ok_or("linked component range differs from archive")
        };
        spans.insert(role, (relocate(lo)?, relocate(hi)?));
    }
    inspect_linked(host, &spans, stage)?;
    Ok(spans)
}

fn inspect_linked(
    bytes: &[u8],
    spans: &Spans,
    stage: Stage,
) -> Answer<BTreeMap<Role, native::Code>> {
    let linked = Linked::read(bytes)?;
    let area = linked.locate()?;
    let code = native::inspect_text(bytes, spans, stage, area.off..area.off + area.length, false)?;
    linked.check_exports(&area, spans)?;
    Ok(code)
}
