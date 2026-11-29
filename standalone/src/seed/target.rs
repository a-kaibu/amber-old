const CORE: &[u8] = b"\0asm\x01\0\0\0";
const COMPONENT: &[u8] = b"\0asm\x0d\0\x01\0";

pub(super) fn identifies(file: &[u8], target: &str) -> bool {
    match target {
        "x86_64-linux" => elf(file, 62),
        "aarch64-linux" => elf(file, 183),
        "x86_64-windows" => pe(file, 0x8664),
        "aarch64-windows" => pe(file, 0xaa64),
        "aarch64-macos" => macho(file) && file.get(4..8) == Some(&0x0100_000cu32.to_le_bytes()),
        "wasm32-browser" => file.starts_with(CORE) && exported(file, 7, b"amber_browser_start"),
        "wasm32-wasi" | "wasm32-wasip3" => {
            file.starts_with(COMPONENT) && exported(file, 11, b"wasi:cli/run@0.3.0")
        }
        _ => false,
    }
}

fn elf(file: &[u8], machine: u16) -> bool {
    file.starts_with(b"\x7fELF\x02\x01") && file.get(18..20) == Some(&machine.to_le_bytes())
}

fn pe(file: &[u8], machine: u16) -> bool {
    let Some(offset) = file
        .get(60..64)
        .and_then(|data| data.try_into().ok())
        .map(u32::from_le_bytes)
    else {
        return false;
    };
    let Some(coff) = file.get(offset as usize..).and_then(|bytes| bytes.get(..6)) else {
        return false;
    };
    file.starts_with(b"MZ") && coff.starts_with(b"PE\0\0") && coff[4..6] == machine.to_le_bytes()
}

pub(super) fn macho(file: &[u8]) -> bool {
    file.starts_with(b"\xcf\xfa\xed\xfe")
}

fn exported(file: &[u8], section_id: u8, name: &[u8]) -> bool {
    let mut sections = &file[8..];
    while let Some((&id, tail)) = sections.split_first() {
        sections = tail;
        let Some(len) = uleb(&mut sections) else {
            return false;
        };
        let Some((data, rest)) = sections.split_at_checked(len as usize) else {
            return false;
        };
        if id == section_id
            && data
                .windows(name.len() + 1)
                .any(|entry| usize::from(entry[0]) == name.len() && &entry[1..] == name)
        {
            return true;
        }
        sections = rest;
    }
    false
}

fn uleb(bytes: &mut &[u8]) -> Option<u32> {
    let mut value = 0;
    for shift in (0..35).step_by(7) {
        let (&byte, tail) = bytes.split_first()?;
        *bytes = tail;
        if shift == 28 && byte >= 16 {
            return None;
        }
        value |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}
