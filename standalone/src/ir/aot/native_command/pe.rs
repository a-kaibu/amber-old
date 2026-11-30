use super::{Answer, PE_TRAILER, Segment, Slot, align, finish_image, patch, slot, snapshot};

pub(super) struct Pe {
    pub bytes: Vec<u8>,
    pub address: usize,
    pub arm64: bool,
    text: Vec<Segment>,
    count: u16,
    coff: usize,
    optional: usize,
    section: usize,
    section_alignment: usize,
    file_alignment: usize,
}

impl Pe {
    pub fn read(bytes: &[u8]) -> Answer<Self> {
        let invalid = "invalid Windows command runtime PE";
        let pe = usize::try_from(word(bytes, 0x3c)?).map_err(|_| invalid)?;
        let coff = pe
            .checked_add(4)
            .filter(|offset| *offset <= bytes.len())
            .ok_or(invalid)?;
        if bytes.get(pe..coff) != Some(b"PE\0\0") || !bytes.starts_with(b"MZ") {
            return Err(invalid.into());
        }
        let arm64 = match half(bytes, coff)? {
            0x8664 => false,
            0xaa64 => true,
            _ => return Err("unsupported Windows command runtime architecture".into()),
        };
        let count = half(bytes, coff + 2)?;
        if !(1..96).contains(&count) {
            return Err("Windows runtime needs room for an additional PE section".into());
        }
        let optional = coff + 20;
        let optional_size = usize::from(half(bytes, coff + 16)?);
        if optional_size < 112
            || half(bytes, optional)? != 0x20b
            || half(bytes, coff + 18)? & 0x2000 != 0
        {
            return Err(invalid.into());
        }
        if optional_size >= 152
            && word(bytes, optional + 108)? >= 5
            && (word(bytes, optional + 144)? != 0 || word(bytes, optional + 148)? != 0)
        {
            return Err("Windows command runtime template must be unsigned".into());
        }
        let section_alignment = word(bytes, optional + 32)? as usize;
        let file_alignment = word(bytes, optional + 36)? as usize;
        if !section_alignment.is_power_of_two()
            || !(512..=65536).contains(&file_alignment)
            || !file_alignment.is_power_of_two()
            || section_alignment < file_alignment
        {
            return Err("invalid Windows runtime PE alignment".into());
        }
        let table = optional + optional_size;
        let section = table + usize::from(count) * 40;
        let headers = word(bytes, optional + 60)? as usize;
        let mut lowest_raw_offset = headers.min(bytes.len());
        let mut last_address = word(bytes, optional + 56)? as usize;
        let mut text = Vec::new();
        for index in 0..usize::from(count) {
            let at = table + index * 40;
            let size = word(bytes, at + 16)? as usize;
            let offset = word(bytes, at + 20)? as usize;
            let address = word(bytes, at + 12)? as usize;
            let virtual_size = word(bytes, at + 8)? as usize;
            if size != 0 {
                lowest_raw_offset = lowest_raw_offset.min(offset);
                offset
                    .checked_add(size)
                    .filter(|end| *end <= bytes.len())
                    .ok_or(invalid)?;
            }
            let end = address.checked_add(virtual_size.max(size)).ok_or(invalid)?;
            last_address = last_address.max(end);
            if size > 0 && word(bytes, at + 36)? & 0x2000_0000 != 0 {
                text.push(Segment {
                    offset,
                    address,
                    size: size.min(virtual_size.max(1)),
                });
            }
        }
        if section + 40 > lowest_raw_offset
            || bytes
                .get(section..section + 40)
                .is_none_or(|space| space.iter().any(|&byte| byte != 0))
        {
            return Err("Windows runtime needs room for an additional PE section header".into());
        }
        Ok(Self {
            bytes: bytes.to_vec(),
            address: align(last_address, section_alignment)?,
            arm64,
            text,
            count,
            coff,
            optional,
            section,
            section_alignment,
            file_alignment,
        })
    }

    pub fn slot(&self, marker: &[u8], before: usize, size: usize) -> Answer<Slot> {
        slot(&self.bytes, &self.text, marker, before, size)
    }

    pub fn finish(
        mut self,
        code: &[u8],
        invoke: (usize, &[u8]),
        metadata: (usize, &[u8]),
        preserve_template: bool,
    ) -> Answer<Vec<u8>> {
        let count = self.coff + 2;
        let size_of_code = self.optional + 4;
        let image_size = self.optional + 56;
        let checksum = self.optional + 64;
        let undo = preserve_template
            .then(|| {
                snapshot(
                    &self.bytes,
                    &[
                        (count, 2),
                        (size_of_code, 4),
                        (image_size, 4),
                        (checksum, 4),
                        (self.section, 40),
                        (invoke.0, invoke.1.len()),
                        (metadata.0, metadata.1.len()),
                    ],
                )
            })
            .transpose()?;
        patch(&mut self.bytes, invoke.0, invoke.1)?;
        patch(&mut self.bytes, metadata.0, metadata.1)?;

        let offset = align(self.bytes.len(), self.file_alignment)?;
        let size = align(code.len(), self.file_alignment)?;
        let end = self
            .address
            .checked_add(code.len())
            .ok_or("Windows command image exceeds PE limits")?;
        let image = align(end, self.section_alignment)?;
        let old_code = word(&self.bytes, size_of_code)? as usize;
        let new_code = old_code
            .checked_add(size)
            .ok_or("Windows command image exceeds PE limits")?;
        let mut header = b".amber\0\0".to_vec();
        for field in [code.len(), self.address, size, offset] {
            header.extend(field_bytes(field)?);
        }
        header.extend([0; 12]); // no PE section relocations or line-number table
        header.extend(0x6000_0020u32.to_le_bytes()); // code, readable, executable
        patch(&mut self.bytes, self.section, &header)?;
        patch(&mut self.bytes, count, &(self.count + 1).to_le_bytes())?;
        patch(&mut self.bytes, size_of_code, &field_bytes(new_code)?)?;
        patch(&mut self.bytes, image_size, &field_bytes(image)?)?;
        patch(&mut self.bytes, checksum, &[0; 4])?;

        let file_end = offset
            .checked_add(size)
            .ok_or("Windows command image exceeds PE limits")?;
        self.bytes.resize(offset, 0);
        self.bytes.extend(code);
        self.bytes.resize(file_end, 0);
        finish_image(self.bytes, undo, PE_TRAILER)
    }
}

fn field_bytes(value: usize) -> Answer<[u8; 4]> {
    u32::try_from(value)
        .map(u32::to_le_bytes)
        .map_err(|_| "Windows command image exceeds PE limits".into())
}

fn bytes<const N: usize>(image: &[u8], offset: usize) -> Answer<[u8; N]> {
    image
        .get(offset..)
        .and_then(|tail| tail.first_chunk())
        .copied()
        .ok_or("truncated Windows runtime PE".into())
}

fn half(image: &[u8], offset: usize) -> Answer<u16> {
    bytes(image, offset).map(u16::from_le_bytes)
}

fn word(image: &[u8], offset: usize) -> Answer<u32> {
    bytes(image, offset).map(u32::from_le_bytes)
}
