use crate::ir::Answer;
use sha2::{Digest, Sha256, Sha384};

const INVALID: &str = "invalid Mach-O code signature in Amber runtime template";
const CONTAINER: u32 = 0xfade_0cc0;
const DIRECTORY: u32 = 0xfade_0c02;

pub(crate) fn adhoc(code_size: usize, text_size: usize) -> Answer<Vec<u8>> {
    const HEADER: usize = 88; // CodeDirectory version 0x20400 through execSegFlags
    const INDEX: usize = 20; // one CodeDirectory slot in the SuperBlob
    const NAME: &[u8] = b"amber.native\0";
    let hash_offset = HEADER + NAME.len();
    let pages = code_size.div_ceil(4096);
    let directory_size = hash_offset + pages * 32;
    let size = INDEX + directory_size;
    let file_size = u32::try_from(code_size).map_err(|_| INVALID)?;
    let mut signature = Vec::new();
    for field in [CONTAINER, size as u32, 1, 0, INDEX as u32] {
        signature.extend(field.to_be_bytes());
    }
    for field in [
        DIRECTORY,
        directory_size as u32,
        0x20400,
        2, // CS_ADHOC
        hash_offset as u32,
        HEADER as u32,
        0,
        pages as u32,
        file_size,
    ] {
        signature.extend(field.to_be_bytes());
    }
    signature.extend([32, 2, 0, 12]); // SHA-256, 4 KiB hashing pages
    signature.extend([0; 32]); // reserved fields, scatter/team offsets, execSegBase
    signature.extend((text_size as u64).to_be_bytes());
    signature.extend(1u64.to_be_bytes()); // CS_EXECSEG_MAIN_BINARY
    signature.extend(NAME);
    signature.resize(size.next_multiple_of(16), 0);
    Ok(signature)
}

pub(crate) fn refresh(file: &mut [u8]) -> Answer<()> {
    let (offset, length) = signature_command(file)?;
    let (code, signatures) = file.split_at_mut_checked(offset).ok_or(INVALID)?;
    let container = signatures.get_mut(..length).ok_or(INVALID)?;
    if big(container, 0)? != CONTAINER {
        return Err(INVALID.into());
    }
    let limit = big(container, 4)? as usize;
    let container = container.get_mut(..limit).ok_or(INVALID)?;
    let count = big(container, 8)? as usize;
    let index_end = count
        .checked_mul(8)
        .and_then(|size| size.checked_add(12))
        .ok_or(INVALID)?;
    if index_end > container.len() {
        return Err(INVALID.into());
    }
    let mut directories = Vec::new();
    for item in (12..index_end).step_by(8) {
        let slot = big(container, item)?;
        let position = big(container, item + 4)? as usize;
        if position < index_end {
            return Err(INVALID.into());
        }
        if slot == 0x10000 && big(container, position + 4)? > 8 {
            return Err("Amber requires an ad-hoc signed Mach-O template".into());
        }
        if big(container, position)? == DIRECTORY {
            directories.push(position);
        }
    }
    if directories.is_empty() {
        return Err(INVALID.into());
    }
    for start in directories {
        let tail = container.get_mut(start..).ok_or(INVALID)?;
        let length = big(tail, 4)? as usize;
        let directory = tail.get_mut(..length).ok_or(INVALID)?;
        rehash(code, directory)?;
    }
    Ok(())
}

fn signature_command(file: &[u8]) -> Answer<(usize, usize)> {
    let count = little(file, 16)?;
    let size = little(file, 20)? as usize;
    let commands = file
        .get(32..)
        .and_then(|data| data.get(..size))
        .ok_or(INVALID)?;
    let mut remaining = commands;
    for _ in 0..count {
        let command = little(remaining, 0)?;
        let size = little(remaining, 4)? as usize;
        let (payload, tail) = remaining.split_at_checked(size).ok_or(INVALID)?;
        if size < 8 {
            return Err(INVALID.into());
        }
        if command == 0x1d {
            return Ok((little(payload, 8)? as usize, little(payload, 12)? as usize));
        }
        remaining = tail;
    }
    Err("Mach-O runtime template needs an ad-hoc signature".into())
}

fn rehash(body: &[u8], directory: &mut [u8]) -> Answer<()> {
    let version = big(directory, 8)?;
    if big(directory, 12)? & 2 == 0 {
        return Err("Amber requires an ad-hoc signed Mach-O template".into());
    }
    if (version >= 0x20100 && big(directory, 44)? != 0)
        || (version >= 0x20500 && big(directory, 92)? != 0)
    {
        return Err("unsupported Mach-O code directory layout in Amber runtime template".into());
    }
    let offset = big(directory, 16)? as usize;
    let pages = big(directory, 28)? as usize;
    let wide = if version >= 0x20300 {
        let limit = directory
            .get(56..64)
            .and_then(|value| value.try_into().ok())
            .ok_or(INVALID)?;
        usize::try_from(u64::from_be_bytes(limit)).map_err(|_| INVALID)?
    } else {
        0
    };
    let limit = if wide != 0 {
        wide
    } else {
        big(directory, 32)? as usize
    };
    let data = body.get(..limit).ok_or(INVALID)?;
    let [width, algorithm, _, page_shift] = directory.get(36..40).ok_or(INVALID)? else {
        unreachable!()
    };
    let (width, algorithm) = (usize::from(*width), *algorithm);
    let page_size = if *page_shift == 0 {
        data.len().max(1)
    } else {
        1usize.checked_shl(u32::from(*page_shift)).ok_or(INVALID)?
    };
    if !matches!((width, algorithm), (32, 2) | (20, 3) | (48, 4))
        || data.len().div_ceil(page_size) != pages
    {
        return Err("unsupported Mach-O code digest layout in Amber runtime template".into());
    }
    let hash_bytes = pages.checked_mul(width).ok_or(INVALID)?;
    let hashes = directory
        .get_mut(offset..)
        .and_then(|bytes| bytes.get_mut(..hash_bytes))
        .ok_or(INVALID)?;
    for (page, slot) in data.chunks(page_size).zip(hashes.chunks_mut(width)) {
        if algorithm == 4 {
            slot.copy_from_slice(&Sha384::digest(page));
        } else {
            slot.copy_from_slice(&Sha256::digest(page)[..width]);
        }
    }
    Ok(())
}

fn little(data: &[u8], offset: usize) -> Answer<u32> {
    word(data, offset).map(u32::from_le_bytes)
}

fn big(data: &[u8], offset: usize) -> Answer<u32> {
    word(data, offset).map(u32::from_be_bytes)
}

fn word(data: &[u8], offset: usize) -> Answer<[u8; 4]> {
    data.get(offset..)
        .and_then(|bytes| bytes.get(..4))
        .and_then(|word| word.try_into().ok())
        .ok_or(INVALID.into())
}
