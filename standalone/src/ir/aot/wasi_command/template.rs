use super::{
    Answer, COMPONENT, CORE, contents, exports, sections, sized, vector, with_count, write_entry,
    write_section,
};
use crate::ir::aot::uleb;

const TEMPLATE: &[u8] = b"amber-compiler-template-v1";

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Undo {
    pub vectors: [(usize, usize); 4],
    pub code_count: usize,
    pub bodies: Vec<(usize, Vec<u8>)>,
    pub data_count: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exports: Option<Vec<u8>>,
}

impl Undo {
    pub(super) fn append(&self, image: &mut Vec<u8>) -> Answer<()> {
        let mut data = Vec::new();
        write_entry(&mut data, TEMPLATE);
        serde_json::to_writer(&mut data, self).map_err(|error| error.to_string())?;
        write_section(image, 0, &data);
        Ok(())
    }
}

pub(in crate::ir) fn recover(image: Vec<u8>) -> Answer<Vec<u8>> {
    let browser = image.starts_with(CORE);
    let parts = sections(&image, if browser { CORE } else { COMPONENT })?;
    let mut journal = None;
    for (index, &(id, mut body)) in parts.iter().enumerate() {
        if id == 0 && sized(&mut body)? == TEMPLATE {
            if journal.replace((index, body)).is_some() {
                return Err("duplicate WASI compiler template journal".into());
            }
        }
    }
    let Some((journal, body)) = journal else {
        return Ok(image);
    };
    let undo: Undo = serde_json::from_slice(body)
        .map_err(|error| format!("invalid WASI compiler template journal: {error}"))?;
    if browser {
        return restore(
            parts
                .into_iter()
                .enumerate()
                .filter_map(|(index, section)| (index != journal).then_some(section))
                .collect(),
            &undo,
        );
    }
    let mut component = COMPONENT.to_vec();
    let mut restored = false;
    for (index, (id, bytes)) in parts.into_iter().enumerate() {
        if index == journal {
            continue;
        }
        if id == 1 && !restored {
            let core = sections(bytes, CORE)?;
            if exports(contents(&core, 7))?.contains_key(b"amber_invoke".as_slice()) {
                write_section(&mut component, 1, &restore(core, &undo)?);
                restored = true;
                continue;
            }
        }
        write_section(&mut component, id, bytes);
    }
    if !restored {
        return Err("missing linked WASI compiler runtime".into());
    }
    Ok(component)
}

fn restore(core: Vec<(u8, &[u8])>, undo: &Undo) -> Answer<Vec<u8>> {
    let mut out = CORE.to_vec();
    for (id, bytes) in core {
        let vector_index = match id {
            1 => Some(0),
            3 => Some(1),
            6 => Some(2),
            11 => Some(3),
            _ => None,
        };
        if let Some(index) = vector_index {
            let (original_count, original_length) = undo.vectors[index];
            let (count, entries) = vector(bytes)?;
            let prefix = entries
                .get(..original_length)
                .ok_or("truncated WASI template section")?;
            if original_count > count {
                return Err("invalid WASI template section count".into());
            }
            write_section(&mut out, id, &with_count(original_count, prefix));
            continue;
        }
        match id {
            10 => {
                let (count, mut entries) = vector(bytes)?;
                if undo.code_count > count || undo.bodies.iter().any(|(i, _)| *i >= undo.code_count)
                {
                    return Err("invalid WASI template function count".into());
                }
                let mut body = Vec::new();
                uleb(&mut body, undo.code_count);
                for i in 0..undo.code_count {
                    let current = sized(&mut entries)?;
                    let original = undo
                        .bodies
                        .iter()
                        .find(|(index, _)| *index == i)
                        .map_or(current, |(_, bytes)| bytes.as_slice());
                    write_entry(&mut body, original);
                }
                if !undo.data_count.is_empty() {
                    write_section(&mut out, 12, &undo.data_count);
                }
                write_section(&mut out, 10, &body);
            }
            12 => {}
            7 => write_section(&mut out, id, undo.exports.as_deref().unwrap_or(bytes)),
            _ => write_section(&mut out, id, bytes),
        }
    }
    Ok(out)
}
