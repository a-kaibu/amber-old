use super::command_text::{COMPILER_COMMAND, CompilerCommand, Entry};
use super::{Answer, Json, Kind, Layout, Program, aot, ssa};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(crate) fn link(image: &[u8], template: Vec<u8>, compiler: &Program) -> Answer<Vec<u8>> {
    let native = aot::native_command::identifies(&template);
    let browser = template.starts_with(aot::wasi_command::CORE);
    let template = if native {
        aot::native_command::recover_template(template)?
    } else {
        aot::wasi_command::recover_template(template)?
    };
    let mut layout = Layout::parse(image)?;
    if !layout.compiler {
        return Err("AOT compiler linking requires module compiler layer bootstrap".into());
    }
    let source = Program::read(image)?;
    let entries = source
        .symbols
        .functions
        .iter()
        .filter_map(|(name, &index)| {
            let signature = &source.symbols.signatures[index];
            signature
                .accepts(signature.inputs.len(), Kind::Text)
                .then_some((name.clone(), signature.inputs.len()))
        })
        .collect::<BTreeMap<_, _>>();
    let arity = entries
        .values()
        .copied()
        .max()
        .ok_or("compiler has no byte entries")?;
    let names = entries
        .iter()
        .map(|(name, &arity)| (name.as_str(), arity))
        .collect::<Vec<_>>();
    let mut params = vec![json!(["selector", "Int"])];
    params.extend((0..arity).map(|i| json!([format!("argument{i}"), "String"])));
    let dispatcher = "$compiler_entry";
    layout.declarations.push(json!([
        "fn",
        dispatcher,
        params,
        "String",
        dispatch(&names, 0)
    ]));
    let bytes = serde_json::to_vec(&json!([
        "amber-ir-v1",
        "compiler",
        "bootstrap",
        layout.declarations
    ]))
    .map_err(|error| error.to_string())?;
    let program = Program::read(&bytes)?;
    let index = program.symbols.lookup_function(dispatcher)?;
    let mut module = ssa::Module::lower_with_imports(&program, index, BTreeMap::new(), true)?;
    aot::integer_words::lower(&mut module, true)?;
    let constants = module
        .integer_words
        .as_mut()
        .expect("managed compiler constants");
    let descriptor = CompilerCommand {
        arity,
        image_sha256: Some(Sha256::digest(image).into()),
        integers: std::mem::take(&mut constants.constants),
        text: std::mem::take(&mut constants.text),
        entries: names
            .into_iter()
            .enumerate()
            .map(|(index, (name, arity))| (name.to_owned(), Entry { index, arity }))
            .collect(),
    };
    let mut bytes = COMPILER_COMMAND.to_vec();
    serde_json::to_writer(&mut bytes, &descriptor).map_err(|error| error.to_string())?;
    // The compiled compiler needs no interpreter image in the old seed slot.
    let template = crate::seed::link(template, COMPILER_COMMAND)?;
    let encoder = aot::Encoder {
        compiler,
        cache: None,
    };
    if native {
        aot::native_command::link_template(&template, &module, &bytes, &encoder, true)
    } else if browser {
        aot::wasi_command::link_browser_template(&template, &module, &bytes, &encoder, true)
    } else {
        aot::wasi_command::link_template(&template, &module, &bytes, &encoder, true)
    }
}

fn dispatch(entries: &[(&str, usize)], base: usize) -> Json {
    if let [(entry, arity)] = entries {
        let mut call = vec![json!("call"), json!(["get", entry])];
        call.extend((0..*arity).map(|i| json!(["get", format!("argument{i}")])));
        return json!([["return", call]]);
    }
    let mid = entries.len() / 2;
    json!([[
        "if",
        ["<", ["get", "selector"], ["int", (base + mid).to_string()]],
        dispatch(&entries[..mid], base),
        dispatch(&entries[mid..], base + mid),
    ]])
}
