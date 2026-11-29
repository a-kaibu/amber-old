pub fn section<'a>(remaining: &mut &'a [u8]) -> Option<(u8, &'a [u8])> {
    let (&id, tail) = remaining.split_first()?;
    *remaining = tail;
    let len = unsigned(remaining)? as usize;
    let (data, next) = remaining.split_at_checked(len)?;
    *remaining = next;
    Some((id, data))
}

pub fn unsigned(bytes: &mut &[u8]) -> Option<u32> {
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
