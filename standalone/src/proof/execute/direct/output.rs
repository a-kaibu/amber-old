use super::Layout;
use crate::ir::Answer;

pub(super) fn describe(layout: &Layout) -> Answer<Vec<u8>> {
    let mut descriptor = Vec::new();
    append(layout, &mut descriptor, 0)?;
    Ok(descriptor)
}

// The native runner reads this tree alongside the flattened return fields.
fn append(layout: &Layout, descriptor: &mut Vec<u8>, depth: usize) -> Answer<()> {
    if depth >= 64 {
        return Err("E_AOT_ENTRY: command result layout exceeds the nesting limit".into());
    }
    match layout {
        Layout::Scalar(kind) if kind == "Int" => descriptor.push(0),
        Layout::Scalar(kind) if kind == "Bool" => descriptor.push(1),
        Layout::Scalar(kind) if kind == "String" => descriptor.push(4),
        Layout::Vector { length, item } => {
            descriptor.push(2);
            count(*length, descriptor)?;
            append(item, descriptor, depth + 1)?;
        }
        Layout::Enum { variants } => {
            descriptor.push(3);
            count(variants.len(), descriptor)?;
            for (tag, constructor) in variants {
                count(constructor.fields.len(), descriptor)?;
                serde_json::to_writer(&mut *descriptor, tag).map_err(|error| error.to_string())?;
                descriptor.push(0);
                for field in &constructor.fields {
                    append(field, descriptor, depth + 1)?;
                }
            }
        }
        Layout::Scalar(_) => return Err("E_AOT_ENTRY: unsupported JSON command result type".into()),
    }
    Ok(())
}

fn count(value: usize, descriptor: &mut Vec<u8>) -> Answer<()> {
    let length = u32::try_from(value).map_err(|_| "E_AOT_ENTRY: command layout is too large")?;
    descriptor.extend(length.to_le_bytes());
    Ok(())
}
