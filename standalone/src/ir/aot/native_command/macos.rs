use super::{Answer, Segment, Slot, Undo, align, patch, slot, snapshot};
use std::ops::Range;

const PAGE: usize = 16384;
const INVALID: &str = "invalid ARM64 Mach-O command runtime";
const TRAILER: &[u8] = b"\0amber-macho-template-v1\n";

struct Mapping {
    command: usize,
    address: u64,
    memory: u64,
    file: Range<usize>,
}

struct Layout {
    text: Mapping,
    instructions: Segment,
    code: Mapping,
    code_size: usize,
    linkedit: Mapping,
    signature_command: usize,
    signature: Range<usize>,
    linkedit_offsets: Vec<usize>,
}

pub(super) struct Mach {
    bytes: Vec<u8>,
    layout: Layout,
    pub address: usize,
}

impl Layout {
    fn read(bytes: &[u8]) -> Answer<Self> {
        if !bytes.starts_with(b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01") || short(bytes, 12)? != 2 {
            return Err(INVALID.into());
        }
        let mut text = None;
        let mut instructions = None;
        let mut code = None;
        let mut code_size = None;
        let mut linkedit = None;
        let mut signature = None;
        let mut offsets = Vec::new();
        let mut last_segment = 0;
        let header_size = 32usize;
        let command_end = header_size
            .checked_add(short(bytes, 20)? as usize)
            .ok_or(INVALID)?;
        if command_end > bytes.len() {
            return Err(INVALID.into());
        }
        let mut cursor = header_size;
        for _ in 0..short(bytes, 16)? {
            let command = &bytes[cursor..command_end];
            let size = short(command, 4)? as usize;
            if size < 8 || size % 8 != 0 || size > command.len() {
                return Err(INVALID.into());
            }
            let command = &command[..size];
            let kind = short(command, 0)?;
            match kind {
                0x19 => {
                    let file = region(command, 40, 48, bytes.len())?;
                    let mapping = Mapping {
                        command: cursor,
                        address: wide(command, 24)?,
                        memory: wide(command, 32)?,
                        file,
                    };
                    let name = field::<16>(command, 8)?;
                    let flags = short(command, 60)?;
                    if name == *b"__TEXT\0\0\0\0\0\0\0\0\0\0" {
                        if text.is_some() || mapping.file.start != 0 || flags != 5 {
                            return Err(INVALID.into());
                        }
                        instructions = Some(text_section(command, &mapping)?);
                        text = Some(mapping);
                    } else if name == *b"__AMBER\0\0\0\0\0\0\0\0\0" {
                        let section = command.get(72..).ok_or(INVALID)?;
                        if code.is_some()
                            || short(command, 64)? != 1
                            || flags != 5
                            || short(command, 56)? != 5
                            || field::<16>(section, 0)? != *b"__code\0\0\0\0\0\0\0\0\0\0"
                            || wide(section, 32)? != mapping.address
                            || short(section, 48)? as usize != mapping.file.start
                            || short(section, 56)? != 0
                            || short(section, 60)? != 0
                        {
                            return Err(INVALID.into());
                        }
                        let length = usize::try_from(wide(section, 40)?).map_err(|_| INVALID)?;
                        if length > mapping.file.len() {
                            return Err(INVALID.into());
                        }
                        code = Some(mapping);
                        code_size = Some(length);
                    } else if name == *b"__LINKEDIT\0\0\0\0\0\0" {
                        if linkedit.is_some() || flags != 1 || short(command, 64)? != 0 {
                            return Err(INVALID.into());
                        }
                        linkedit = Some(mapping);
                    }
                    last_segment = cursor;
                }
                0x1d => {
                    let start = short(command, 8)? as usize;
                    let count = short(command, 12)? as usize;
                    if signature.replace((cursor, start, count)).is_some() {
                        return Err(INVALID.into());
                    }
                }
                _ => {
                    for &offset in linkedit_fields(kind) {
                        if short(command, offset)? != 0 {
                            offsets.push(cursor + offset);
                        }
                    }
                }
            }
            cursor += size;
        }
        let text = text.ok_or(INVALID)?;
        let code = code.ok_or("Mach-O template has no Amber code section")?;
        let linkedit = linkedit.ok_or(INVALID)?;
        let (signature_command, start, count) = signature.ok_or(INVALID)?;
        if cursor != command_end
            || text.file.end < command_end
            || text.file.end > code.file.start
            || code.file.start % PAGE != 0
            || code.file.end % PAGE != 0
            || code.address % PAGE as u64 != 0
            || text.address % PAGE as u64 != 0
            || code.file.len() as u64 != code.memory
            || code.file.end != linkedit.file.start
            || code.address.checked_add(code.memory) != Some(linkedit.address)
            || linkedit.command != last_segment
            || start < linkedit.file.start
            || start.checked_add(count) != Some(bytes.len())
            || linkedit.file.end != bytes.len()
        {
            return Err(INVALID.into());
        }
        for &offset in &offsets {
            if !(linkedit.file.start..=start).contains(&(short(bytes, offset)? as usize)) {
                return Err(INVALID.into());
            }
        }
        Ok(Self {
            text,
            instructions: instructions.ok_or(INVALID)?,
            code,
            code_size: code_size.ok_or(INVALID)?,
            linkedit,
            signature_command,
            signature: start..bytes.len(),
            linkedit_offsets: offsets,
        })
    }

    fn blank(&self, bytes: &[u8]) -> bool {
        self.code_size == PAGE
            && self.code.file.len() == PAGE
            && bytes[self.code.file.clone()].iter().all(|&byte| byte == 0)
    }
}

impl Mach {
    pub fn read(bytes: &[u8]) -> Answer<Self> {
        let layout = Layout::read(bytes)?;
        if !layout.blank(bytes) {
            return Err("Mach-O template needs a blank Amber code section".into());
        }
        let address = layout
            .code
            .address
            .checked_sub(layout.text.address)
            .and_then(|address| usize::try_from(address).ok())
            .ok_or(INVALID)?;
        Ok(Self {
            bytes: bytes.to_vec(),
            layout,
            address,
        })
    }

    pub fn slot(&self, marker: &[u8], before: usize, size: usize) -> Answer<Slot> {
        slot(
            &self.bytes,
            std::slice::from_ref(&self.layout.instructions),
            marker,
            before,
            size,
        )
    }

    pub fn finish(
        mut self,
        code: &[u8],
        invoke: (usize, &[u8]),
        metadata: (usize, &[u8]),
        preserve: bool,
    ) -> Answer<Vec<u8>> {
        let layout = self.layout;
        let mut payload = code.to_vec();
        if preserve {
            let mut ranges = vec![
                (layout.code.command + 32, 8),  // segment vmsize
                (layout.code.command + 48, 8),  // segment filesize
                (layout.code.command + 112, 8), // section size
                (layout.linkedit.command + 24, 32),
                (layout.signature_command + 8, 8),
                (invoke.0, invoke.1.len()),
                (metadata.0, metadata.1.len()),
            ];
            ranges.extend(layout.linkedit_offsets.iter().map(|&field| (field, 4)));
            let undo = snapshot(&self.bytes, &ranges)?;
            let start = payload.len();
            serde_json::to_writer(&mut payload, &undo).map_err(|error| error.to_string())?;
            let length = payload.len() - start;
            payload.extend(&self.bytes[layout.signature.clone()]);
            payload.extend(narrow(layout.signature.len())?);
            payload.extend(narrow(length)?);
            payload.extend(TRAILER);
        }
        let reserved = align(payload.len(), PAGE)?;
        let linkedit = layout
            .code
            .file
            .start
            .checked_add(reserved)
            .ok_or(INVALID)?;
        let signature = linkedit
            .checked_add(layout.signature.start - layout.linkedit.file.start)
            .ok_or(INVALID)?;
        let signed = crate::seed::codesign::adhoc(signature, layout.text.file.len())?;
        let linkedit_size = (signature - linkedit)
            .checked_add(signed.len())
            .ok_or(INVALID)?;
        let linkedit_address = layout
            .code
            .address
            .checked_add(reserved as u64)
            .ok_or(INVALID)?;
        let linkedit_memory = align(linkedit_size, PAGE)?;

        let bytes = &mut self.bytes;
        patch(bytes, invoke.0, invoke.1)?;
        patch(bytes, metadata.0, metadata.1)?;
        for (field, value) in [
            (layout.code.command + 32, reserved as u64),
            (layout.code.command + 48, reserved as u64),
            (layout.code.command + 112, payload.len() as u64),
            (layout.linkedit.command + 24, linkedit_address),
            (layout.linkedit.command + 32, linkedit_memory as u64),
            (layout.linkedit.command + 40, linkedit as u64),
            (layout.linkedit.command + 48, linkedit_size as u64),
        ] {
            patch(bytes, field, &value.to_le_bytes())?;
        }
        for field in layout.linkedit_offsets {
            let offset = short(bytes, field)? as usize - layout.linkedit.file.start;
            patch(bytes, field, &narrow(linkedit + offset)?)?;
        }
        patch(bytes, layout.signature_command + 8, &narrow(signature)?)?;
        patch(bytes, layout.signature_command + 12, &narrow(signed.len())?)?;

        bytes.truncate(layout.signature.start);
        let tables = bytes.split_off(layout.linkedit.file.start);
        bytes.truncate(layout.code.file.start);
        bytes.extend(payload);
        bytes.resize(linkedit, 0);
        bytes.extend(tables);
        bytes.extend(signed);
        crate::seed::codesign::refresh(bytes)?;
        Ok(self.bytes)
    }
}

pub(super) fn recover(mut image: Vec<u8>) -> Answer<Vec<u8>> {
    let layout = Layout::read(&image)?;
    if layout.blank(&image) {
        return Ok(image);
    }
    let invalid = "invalid Mach-O compiler template journal";
    let end = layout.code.file.start + layout.code_size;
    let journal = image[layout.code.file.start..end]
        .strip_suffix(TRAILER)
        .ok_or(invalid)?;
    let undo_length = short(journal, journal.len().checked_sub(4).ok_or(invalid)?)? as usize;
    let footer = journal.len().checked_sub(8).ok_or(invalid)?;
    let signature_length = short(journal, footer)? as usize;
    let signature_start = footer.checked_sub(signature_length).ok_or(invalid)?;
    let undo_start = signature_start.checked_sub(undo_length).ok_or(invalid)?;
    let undo: Undo =
        serde_json::from_slice(&journal[undo_start..signature_start]).map_err(|_| invalid)?;
    let original_signature = journal[signature_start..footer].to_vec();
    let tables = image[layout.linkedit.file.start..layout.signature.start].to_vec();
    image.truncate(layout.code.file.start);
    for (offset, bytes) in undo.patches {
        patch(&mut image, offset, &bytes)?;
    }
    let original_linkedit = layout.code.file.start.checked_add(PAGE).ok_or(invalid)?;
    if original_linkedit
        .checked_add(tables.len())
        .and_then(|end| end.checked_add(original_signature.len()))
        != Some(undo.length)
    {
        return Err(invalid.into());
    }
    image.resize(original_linkedit, 0);
    image.extend(tables);
    image.extend(original_signature);
    Ok(image)
}

fn text_section(command: &[u8], mapping: &Mapping) -> Answer<Segment> {
    let sections = command.get(72..).ok_or(INVALID)?;
    if sections.len() % 80 != 0 || sections.len() / 80 != short(command, 64)? as usize {
        return Err(INVALID.into());
    }
    // Embedded runtime templates live in the same segment's constants.
    // The invocation anchors belong to the template's instruction section.
    let section = sections
        .chunks_exact(80)
        .find(|section| section.starts_with(b"__text\0"))
        .ok_or(INVALID)?;
    let offset = short(section, 48)? as usize;
    let size = usize::try_from(wide(section, 40)?).map_err(|_| INVALID)?;
    if wide(section, 32)?.checked_sub(mapping.address) != Some(offset as u64)
        || offset
            .checked_add(size)
            .is_none_or(|end| end > mapping.file.end)
        || short(section, 64)? & 0x80000400 == 0
    {
        return Err(INVALID.into());
    }
    Ok(Segment {
        offset,
        address: offset,
        size,
    })
}

// File offsets in load commands that point into the relocated __LINKEDIT.
fn linkedit_fields(command: u32) -> &'static [usize] {
    match command {
        0x02 => &[8, 16],                          // LC_SYMTAB
        0x0b => &[32, 40, 48, 56, 64, 72],         // LC_DYSYMTAB
        0x22 | 0x80000022 => &[8, 16, 24, 32, 40], // LC_DYLD_INFO[_ONLY]
        0x1e | 0x26 | 0x29 | 0x2b | 0x2e | 0x80000033 | 0x80000034 | 0x36 | 0x37 | 0x38 => &[8],
        _ => &[],
    }
}

fn region(data: &[u8], start: usize, count: usize, maximum: usize) -> Answer<Range<usize>> {
    let from = usize::try_from(wide(data, start)?).map_err(|_| INVALID)?;
    let len = usize::try_from(wide(data, count)?).map_err(|_| INVALID)?;
    let to = from
        .checked_add(len)
        .filter(|&end| end <= maximum)
        .ok_or(INVALID)?;
    Ok(from..to)
}

fn field<const N: usize>(bytes: &[u8], offset: usize) -> Answer<[u8; N]> {
    bytes
        .get(offset..)
        .and_then(|tail| tail.first_chunk())
        .copied()
        .ok_or(INVALID.into())
}

fn short(bytes: &[u8], offset: usize) -> Answer<u32> {
    field(bytes, offset).map(u32::from_le_bytes)
}

fn wide(bytes: &[u8], offset: usize) -> Answer<u64> {
    field(bytes, offset).map(u64::from_le_bytes)
}

fn narrow(value: usize) -> Answer<[u8; 4]> {
    u32::try_from(value)
        .map(u32::to_le_bytes)
        .map_err(|_| INVALID.into())
}
