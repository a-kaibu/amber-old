use super::{Answer, Encoder, sleb, ssa, tail::argument_words, uleb, wasm_code};
use crate::ir::{COMMAND_FAILED, COMMAND_PAYLOAD};
use crate::proof::STATUS_COMMAND;
use crate::wasm_format::{section, unsigned};
use std::collections::BTreeMap;

mod template;
pub(in crate::ir) use template::recover as recover_template;

pub(in crate::ir) const CORE: &[u8] = b"\0asm\x01\0\0\0";
const COMPONENT: &[u8] = b"\0asm\x0d\0\x01\0";
#[cfg(not(feature = "command-runtime"))]
const RUNNER: &[u8] = include_bytes!("wasi_command/runner.wasm");
#[cfg(not(feature = "command-runtime"))]
const NETWORK_RUNNER: &[u8] = include_bytes!("wasi_command/network.wasm");
#[cfg(feature = "command-runtime")]
const RUNNER: &[u8] = b"";
#[cfg(feature = "command-runtime")]
const NETWORK_RUNNER: &[u8] = b"";
#[cfg(not(feature = "command-runtime"))]
const BROWSER_RUNNER: &[u8] = include_bytes!("wasi_command/browser.wasm");
#[cfg(feature = "command-runtime")]
const BROWSER_RUNNER: &[u8] = b"";

pub(in crate::ir) fn emit_browser(
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    link_browser_template(BROWSER_RUNNER, module, descriptor, encoder, false)
}

pub(in crate::ir) fn link_browser_template(
    template: &[u8],
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
    preserve_template: bool,
) -> Answer<Vec<u8>> {
    let core = sections(template, CORE)?;
    if imported_functions(contents(&core, 2))? != 0 {
        return Err("the standalone browser command runner must have no imports".into());
    }
    let exports = exports(contents(&core, 7))?;
    if descriptor.starts_with(STATUS_COMMAND)
        && !exports.contains_key(b"amber_browser_status".as_slice())
    {
        return Err("the browser command runner has no status entry".into());
    }
    let invoke = *exports
        .get(b"amber_invoke".as_slice())
        .ok_or("the browser command runner has no Amber link slots")?;
    let (mut output, undo) = link(
        &core,
        invoke,
        &exports,
        module,
        descriptor,
        encoder,
        preserve_template,
    )?;
    if let Some(undo) = undo {
        undo.append(&mut output)?;
    }
    Ok(output)
}

pub(in crate::ir) fn emit(
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let runner = if module.imports.values().any(|import| import.uses_network()) {
        NETWORK_RUNNER
    } else {
        RUNNER
    };
    link_template(runner, module, descriptor, encoder, false)
}

pub(in crate::ir) fn link_template(
    template: &[u8],
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
    preserve_template: bool,
) -> Answer<Vec<u8>> {
    let mut component = COMPONENT.to_vec();
    let mut linked = false;
    let mut journal = None;
    for (id, bytes) in sections(template, COMPONENT)? {
        if id == 1 && !linked {
            let core = sections(bytes, CORE)?;
            let exports = exports(contents(&core, 7))?;
            if let Some(&invoke) = exports.get(b"amber_invoke".as_slice()) {
                let (linked_core, undo) = link(
                    &core,
                    invoke,
                    &exports,
                    module,
                    descriptor,
                    encoder,
                    preserve_template,
                )?;
                journal = undo;
                write_section(&mut component, id, &linked_core);
                linked = true;
                continue;
            }
        }
        write_section(&mut component, id, bytes);
    }
    if !linked {
        return Err("the WASI command runner has no Amber link slots".into());
    }
    if let Some(journal) = journal {
        journal.append(&mut component)?;
    }
    Ok(component)
}

fn link(
    core: &[(u8, &[u8])],
    invoke: usize,
    exports: &BTreeMap<&[u8], usize>,
    module: &ssa::Module,
    descriptor: &[u8],
    encoder: &Encoder<'_, '_>,
    preserve_template: bool,
) -> Answer<(Vec<u8>, Option<template::Undo>)> {
    let imported = imported_functions(contents(core, 2))?;
    let (type_count, types) = vector(contents(core, 1))?;
    let (function_count, functions) = vector(contents(core, 3))?;
    let (code_count, mut bodies) = vector(contents(core, 10))?;
    let (global_count, globals) = vector(contents(core, 6))?;
    let (data_count, data) = vector(contents(core, 11))?;
    if function_count != code_count || global_count == 0 || data_count == 0 {
        return Err("invalid WASI command runner module".into());
    }
    let mut undo = preserve_template.then(|| template::Undo {
        vectors: [
            (type_count, types.len()),
            (function_count, functions.len()),
            (global_count, globals.len()),
            (data_count, data.len()),
        ],
        code_count,
        bodies: Vec::new(),
        data_count: contents(core, 12).to_vec(),
        exports: exports
            .contains_key(b"amber_browser_start".as_slice())
            .then(|| contents(core, 7).to_vec()),
    });
    let mut types = types.to_vec();
    let mut functions = functions.to_vec();
    let mut added = Vec::new();
    let mut indexes = BTreeMap::new();
    let function_base = imported + function_count;
    let effect = *exports
        .get(b"amber_command_effect".as_slice())
        .ok_or("missing WASI effect adapter")?;
    for (index, operation, arguments, optional) in module.command_operations() {
        indexes.insert(index, function_base + added.len());
        function_type(&mut types, arguments, 1 + usize::from(optional));
        uleb(&mut functions, type_count + added.len());
        added.push(effect_body(
            global_count,
            effect,
            operation,
            arguments,
            optional,
        ));
    }
    let indirect = module.functions.values().any(wasm_code::needs_frame);
    let failure = (!added.is_empty() || indirect).then(|| {
        let index = function_base + added.len();
        function_type(&mut types, 0, 1);
        uleb(&mut functions, type_count + added.len());
        added.push(effect_body(global_count, effect, COMMAND_FAILED, 0, false));
        index
    });
    let frames = if indirect {
        let push = function_base + added.len();
        for (name, result) in [
            (b"amber_frame_push".as_slice(), true),
            (b"amber_frame_pop".as_slice(), false),
        ] {
            let adapter = *exports
                .get(name)
                .ok_or("Wasm command runner has no indirect call-frame adapter")?;
            function_type(&mut types, 1, usize::from(result));
            uleb(&mut functions, type_count + added.len());
            added.push(frame_adapter(global_count, adapter, result));
        }
        Some(wasm_code::Frames {
            first_function: function_base + added.len(),
            push,
            pop: push + 1,
            module,
        })
    } else {
        None
    };
    let app_base = added.len();
    for (i, (&index, function)) in module.functions.iter().enumerate() {
        indexes.insert(index, function_base + app_base + i);
        if frames.is_some() {
            function_type(&mut types, 2, 0);
        } else {
            function_type(&mut types, function.parameters, function.returns.len());
        }
        uleb(&mut functions, type_count + app_base + i);
    }
    for (&index, function) in &module.functions {
        added.push(wasm_code::emit(
            (index, function),
            &indexes,
            &mut None,
            failure,
            frames,
            encoder,
        )?);
    }

    let entry = &module.functions[&module.entry];
    let metadata = *exports
        .get(b"amber_metadata".as_slice())
        .ok_or("missing WASI metadata slot")?;
    let index_of_body = |index: usize| {
        index
            .checked_sub(imported)
            .filter(|&index| index < code_count)
            .ok_or("invalid WASI command link slot")
    };
    let invoke = index_of_body(invoke)?;
    let metadata = index_of_body(metadata)?;
    let mut code = Vec::new();
    uleb(&mut code, code_count + added.len());
    for i in 0..code_count {
        let original = sized(&mut bodies)?;
        let replacement = if i == invoke {
            let function = indexes[&module.entry];
            if let Some(frames) = frames {
                invoke_indirect(
                    global_count,
                    function,
                    wasm_code::frame_bytes(entry.parameters)?,
                    wasm_code::frame_bytes(argument_words(module, module.entry, entry.parameters))?,
                    frames,
                )
            } else {
                invoke_body(
                    global_count,
                    function,
                    entry.parameters,
                    entry.returns.len(),
                )
            }
        } else if i == metadata {
            metadata_body(data_count, descriptor.len())?
        } else {
            write_entry(&mut code, original);
            continue;
        };
        if let Some(undo) = &mut undo {
            undo.bodies.push((i, original.to_vec()));
        }
        write_entry(&mut code, &replacement);
    }
    if !bodies.is_empty() {
        return Err("unexpected bytes at end of WASI code section".into());
    }
    for body in &added {
        write_entry(&mut code, body);
    }

    let mut data_count_section = Vec::new();
    uleb(&mut data_count_section, data_count + 1);
    let mut output = CORE.to_vec();
    for &(id, bytes) in core {
        let replacement = match id {
            1 => with_count(type_count + added.len(), &types),
            3 => with_count(function_count + added.len(), &functions),
            6 => {
                let mut output = with_count(global_count + 1, globals);
                output.extend([0x7f, 1, 0x41, 0, 0x0b]); // mutable i32 context pointer
                output
            }
            7 if exports.contains_key(b"amber_browser_start".as_slice()) => {
                browser_exports(bytes, descriptor.starts_with(STATUS_COMMAND))?
            }
            10 => {
                write_section(&mut output, 12, &data_count_section);
                write_section(&mut output, 10, &code);
                continue;
            }
            11 => {
                let mut output = with_count(data_count + 1, data);
                output.push(1); // passive data segment
                write_entry(&mut output, descriptor);
                output
            }
            12 => continue, // written immediately before code
            _ => {
                write_section(&mut output, id, bytes);
                continue;
            }
        };
        write_section(&mut output, id, &replacement);
    }
    Ok((output, undo))
}

fn function_type(types: &mut Vec<u8>, parameters: usize, results: usize) {
    types.push(0x60);
    uleb(types, parameters);
    types.extend(std::iter::repeat_n(0x7e, parameters));
    uleb(types, results);
    types.extend(std::iter::repeat_n(0x7e, results));
}

fn frame_adapter(global: usize, function: usize, returns_address: bool) -> Vec<u8> {
    let mut body = vec![0, 0x23]; // no locals; global.get context
    uleb(&mut body, global);
    body.extend([0x20, 0, 0xa7, 0x10]); // local.get word count or address; i32.wrap_i64; call
    uleb(&mut body, function);
    if returns_address {
        body.push(0xad); // i64.extend_i32_u
    }
    body.push(0x0b);
    body
}

fn invoke_indirect(
    global: usize,
    function: usize,
    argument_bytes: u32,
    capacity_bytes: u32,
    frames: wasm_code::Frames<'_>,
) -> Vec<u8> {
    // Locals 3 and 4 store the previous context and the input frame.
    let mut body = vec![2, 1, 0x7f, 1, 0x7e, 0x23];
    uleb(&mut body, global);
    body.extend([0x21, 3, 0x20, 2, 0x24]);
    uleb(&mut body, global);
    body.push(0x42);
    sleb(&mut body, i64::from((capacity_bytes / 8).max(1)));
    body.push(0x10);
    uleb(&mut body, frames.push);
    body.extend([0x22, 4, 0x50, 0x04, 0x40]); // local.tee frame; i64.eqz; if
    body.extend([0x20, 3, 0x24]); // restore context before returning on allocation failure
    uleb(&mut body, global);
    body.extend([0x0f, 0x0b]); // return; end if
    if argument_bytes != 0 {
        body.extend([0x20, 4, 0xa7, 0x20, 0, 0x41]); // destination, source, length
        sleb(&mut body, i64::from(argument_bytes as i32));
        body.extend([0xfc, 10, 0, 0]); // memory.copy memory 0 to memory 0
    }
    body.extend([0x20, 4, 0x20, 1, 0xad, 0x10]); // input frame and host result pointer
    uleb(&mut body, function);
    body.extend([0x20, 4, 0x10]);
    uleb(&mut body, frames.pop);
    body.extend([0x20, 3, 0x24]);
    uleb(&mut body, global);
    body.push(0x0b);
    body
}

fn metadata_body(data: usize, length: usize) -> Answer<Vec<u8>> {
    let length =
        i32::try_from(length).map_err(|_| "WASI command descriptor exceeds wasm32 memory")?;
    let mut body = vec![0, 0x20, 0, 0x04, 0x40]; // no locals; if output != 0
    body.extend([0x20, 0, 0x41, 0, 0x41]); // destination, data offset, length
    sleb(&mut body, i64::from(length));
    body.extend([0xfc, 8]); // memory.init data, memory 0
    uleb(&mut body, data);
    body.extend([0, 0x0b, 0x41]); // end if; return length
    sleb(&mut body, i64::from(length));
    body.push(0x0b);
    Ok(body)
}

fn effect_body(
    global: usize,
    effect: usize,
    tag: i32,
    parameters: usize,
    optional: bool,
) -> Vec<u8> {
    let mut body = vec![0]; // no locals
    effect_call(&mut body, global, effect, tag, parameters);
    if optional {
        // The first call leaves the option tag on the stack. Read its payload
        // from the same context without dispatching another effect.
        effect_call(&mut body, global, effect, COMMAND_PAYLOAD, 0);
    }
    body.push(0x0b);
    body
}

fn effect_call(body: &mut Vec<u8>, global: usize, effect: usize, tag: i32, parameters: usize) {
    body.push(0x23); // global.get context
    uleb(body, global);
    body.push(0x41);
    sleb(body, i64::from(tag));
    for index in 0..3 {
        if index < parameters {
            body.extend([0x20, index as u8]); // local.get argument
        } else {
            body.extend([0x42, 0]); // unused argument
        }
    }
    body.push(0x10);
    uleb(body, effect);
}

fn invoke_body(global: usize, function: usize, arity: usize, words: usize) -> Vec<u8> {
    let mut body = Vec::new();
    uleb(&mut body, 1 + usize::from(words > 0));
    if words > 0 {
        uleb(&mut body, words);
        body.push(0x7e);
    }
    body.extend([1, 0x7f, 0x23]); // i32 local for the previous context
    uleb(&mut body, global);
    body.push(0x21); // local.set previous context
    uleb(&mut body, 3 + words);
    body.extend([0x20, 2, 0x24]); // local.get context; global.set
    uleb(&mut body, global);
    for index in 0..arity {
        body.extend([0x20, 0, 0x29, 3]); // local.get arguments; i64.load
        uleb(&mut body, index * 8);
    }
    body.push(0x10);
    uleb(&mut body, function);
    for index in (0..words).rev() {
        body.push(0x21); // local.set a returned word
        uleb(&mut body, index + 3);
    }
    for index in 0..words {
        body.extend([0x20, 1, 0x20]); // local.get result pointer; local.get word
        uleb(&mut body, index + 3);
        body.extend([0x37, 3]); // i64.store
        uleb(&mut body, index * 8);
    }
    body.push(0x20); // local.get previous context
    uleb(&mut body, 3 + words);
    body.push(0x24); // global.set
    uleb(&mut body, global);
    body.push(0x0b);
    body
}

fn sections<'a>(bytes: &'a [u8], header: &[u8]) -> Answer<Vec<(u8, &'a [u8])>> {
    let mut remaining = bytes
        .strip_prefix(header)
        .ok_or("invalid WASI command runner header")?;
    let mut output = Vec::new();
    while !remaining.is_empty() {
        output.push(section(&mut remaining).ok_or("invalid WASI command runner section")?);
    }
    Ok(output)
}

fn contents<'a>(sections: &[(u8, &'a [u8])], id: u8) -> &'a [u8] {
    sections
        .iter()
        .find(|(section, _)| *section == id)
        .map_or(&[], |(_, bytes)| bytes)
}

fn vector(mut bytes: &[u8]) -> Answer<(usize, &[u8])> {
    let count = unsigned(&mut bytes).ok_or("invalid WASI runner vector count")? as usize;
    Ok((count, bytes))
}

fn sized<'a>(bytes: &mut &'a [u8]) -> Answer<&'a [u8]> {
    let length = unsigned(bytes).ok_or("missing WASI section entry length")? as usize;
    let (entry, remaining) = bytes
        .split_at_checked(length)
        .ok_or("truncated WASI section entry")?;
    *bytes = remaining;
    Ok(entry)
}

fn imported_functions(bytes: &[u8]) -> Answer<usize> {
    if bytes.is_empty() {
        return Ok(0);
    }
    let (count, mut data) = vector(bytes)?;
    for _ in 0..count {
        sized(&mut data)?;
        sized(&mut data)?;
        data = data
            .strip_prefix(&[0])
            .ok_or("WASI command runner must import only core functions")?;
        unsigned(&mut data).ok_or("missing WASI import type")?;
    }
    if !data.is_empty() {
        return Err("unexpected bytes after WASI runner imports".into());
    }
    Ok(count)
}

fn browser_exports(bytes: &[u8], status: bool) -> Answer<Vec<u8>> {
    let (count, mut remaining) = vector(bytes)?;
    let mut public = Vec::new();
    let mut kept = 0;
    for _ in 0..count {
        let entry = remaining;
        let name = sized(&mut remaining)?;
        let payload = remaining;
        remaining = remaining.get(1..).ok_or("missing Wasm export kind")?;
        unsigned(&mut remaining).ok_or("invalid Wasm export index")?;
        match name {
            b"amber_browser_status" if status => {
                write_entry(&mut public, b"main");
                public.extend(&payload[..payload.len() - remaining.len()]);
                kept += 1;
            }
            b"main"
            | b"amber_browser_status"
            | b"amber_invoke"
            | b"amber_metadata"
            | b"amber_command_effect"
            | b"amber_frame_push"
            | b"amber_frame_pop" => {}
            _ => {
                public.extend(&entry[..entry.len() - remaining.len()]);
                kept += 1;
            }
        }
    }
    if !remaining.is_empty() {
        return Err("unexpected bytes after Wasm runner exports".into());
    }
    Ok(with_count(kept, &public))
}

fn exports(bytes: &[u8]) -> Answer<BTreeMap<&[u8], usize>> {
    let (count, mut data) = vector(bytes)?;
    let mut exported = BTreeMap::new();
    for _ in 0..count {
        let name = sized(&mut data)?;
        let (&kind, remaining) = data.split_first().ok_or("missing WASI export kind")?;
        data = remaining;
        let index = unsigned(&mut data).ok_or("missing WASI export index")? as usize;
        if kind == 0 {
            exported.insert(name, index);
        }
    }
    Ok(exported)
}

fn with_count(count: usize, bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::new();
    uleb(&mut result, count);
    result.extend(bytes);
    result
}

fn write_section(output: &mut Vec<u8>, id: u8, bytes: &[u8]) {
    output.push(id);
    write_entry(output, bytes);
}

fn write_entry(output: &mut Vec<u8>, bytes: &[u8]) {
    uleb(output, bytes.len());
    output.extend(bytes);
}
