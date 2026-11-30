use super::{Answer, Builtin, Program, Value, ssa};
use crate::artifact_cache::Cache;
use std::collections::BTreeMap;

pub(in crate::ir) mod aarch64;
pub(super) mod bounds;
pub(in crate::ir) mod macho;
mod operations;
pub(in crate::ir) mod pe;
mod relocations;
mod wasm_code;
mod wide;
mod x86_code;

use x86_code::emit as x86_64;

pub(super) struct Encoder<'a, 'cache> {
    pub compiler: &'a Program,
    pub cache: Option<&'a Cache<'cache>>,
}

impl Encoder<'_, '_> {
    fn object(&self, entry: &str, inputs: &[&[u8]]) -> Answer<Vec<u8>> {
        let assemble = || {
            self.compiler
                .text_entry(entry, inputs, &mut crate::no_solver)
        };
        match self.cache {
            Some(cache) => cache.object(entry, inputs, assemble),
            None => assemble(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Width {
    Word,
    Double,
}

impl Width {
    fn bytes(self) -> usize {
        match self {
            Self::Word => 8,
            Self::Double => 16,
        }
    }

    fn bits(self) -> u64 {
        match self {
            Self::Word => 64,
            Self::Double => 128,
        }
    }
}

pub(super) fn elf(
    module: &ssa::Module,
    width: Width,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let startup = [
        0x89, 0xc7, // mov edi, eax
        0x83, 0xf7, 0x01, // xor edi, 1 (true exits with status zero)
        0xb8, 60, 0, 0, 0, // mov eax, SYS_exit
        0x0f, 0x05, // syscall
    ];
    let code = x86_64(module, &startup, width, encoder)?;
    link_elf(encoder.compiler, &code, b"x86_64")
}

fn link_elf(compiler: &Program, code: &[u8], architecture: &[u8]) -> Answer<Vec<u8>> {
    compiler.text_entry(
        "a_link_linux_elf",
        &[code, architecture],
        &mut crate::no_solver,
    )
}

pub(super) fn integer_command(
    module: &ssa::Module,
    name: &str,
    (minimum, maximum): (i64, i64),
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let mut prefix = Vec::new();
    prefix.extend([0x48, 0x8d, 0x3d, 0, 0, 0, 0]); // lea rdi, [rip + compute]
    prefix.extend([0x48, 0x8d, 0x35, 0, 0, 0, 0]); // lea rsi, [rip + name]
    prefix.extend([0x48, 0xba]); // movabs rdx, minimum
    prefix.extend(minimum.to_le_bytes());
    prefix.extend([0x48, 0xb9]); // movabs rcx, maximum
    prefix.extend(maximum.to_le_bytes());
    prefix.extend([0x4c, 0x8b, 0x04, 0x24]); // mov r8, [rsp] (argc)
    prefix.extend([0xe8, 2, 0, 0, 0, 0x0f, 0x0b]); // call runner; ud2
    prefix.extend(include_bytes!("aot/integer_command/entry.bin"));
    let label = prefix.len();
    prefix.extend(name.as_bytes());
    prefix.push(0);
    let thunk = prefix.len();
    prefix.push(0x57); // push rdi for the Amber ABI
    prefix[3..7].copy_from_slice(&((thunk - 7) as i32).to_le_bytes());
    prefix[10..14].copy_from_slice(&((label - 14) as i32).to_le_bytes());
    let result = [0x48, 0x83, 0xc4, 0x08, 0xc3]; // add rsp, 8; ret
    let code = x86_code::emit_entry(module, prefix, &result, Width::Word, encoder)?;
    link_elf(encoder.compiler, &code, b"x86_64")
}

fn numeric_tag(builtin: Builtin) -> u8 {
    match builtin {
        Builtin::Add => 10,
        Builtin::Sub => 11,
        Builtin::Mul => 12,
        Builtin::Neg => 13,
        Builtin::Not => 14,
        Builtin::Equal | Builtin::IntEqual => 15,
        Builtin::Different => 16,
        Builtin::Less => 17,
        Builtin::LessEqual => 18,
        Builtin::Greater => 19,
        Builtin::GreaterEqual => 20,
        Builtin::LimbLow => 21,
        Builtin::LimbHigh => 22,
        Builtin::BoolAnd => 23,
        Builtin::BoolOr => 24,
        Builtin::Div => 25,
        Builtin::Mod => 26,
        _ => unreachable!("validated AOT numeric operation"),
    }
}

pub(super) fn wasm(
    module: &ssa::Module,
    component: bool,
    arbitrary: bool,
    encoder: &Encoder<'_, '_>,
) -> Answer<Vec<u8>> {
    let mut runtime = arbitrary.then(wide::Wide::load).transpose()?;
    let function_base = runtime
        .as_ref()
        .map_or(0, |runtime| runtime.functions.count);
    let type_base = runtime.as_ref().map_or(0, |runtime| runtime.types.count);
    let mut function_indexes = BTreeMap::new();
    let mut types = Vec::new();
    let mut functions = Vec::new();
    let mut bodies = Vec::new();
    let count = module.functions.len() + 1 + function_base;
    uleb(&mut types, module.functions.len() + 1 + type_base);
    uleb(&mut functions, count);
    uleb(&mut bodies, count);
    if let Some(runtime) = &runtime {
        types.extend(runtime.types.data);
        functions.extend(runtime.functions.data);
        bodies.extend(runtime.bodies.data);
    }
    for (number, (&source_index, function)) in module.functions.iter().enumerate() {
        function_indexes.insert(source_index, function_base + number);
        let arity = function.parameters;
        types.push(0x60); // function type
        uleb(&mut types, arity);
        types.extend(std::iter::repeat_n(0x7e, arity)); // one i64 per scalar
        uleb(&mut types, function.returns.len());
        types.extend(std::iter::repeat_n(0x7e, function.returns.len()));
        uleb(&mut functions, type_base + number);
    }
    for function in module.functions.values() {
        let body = wasm_code::emit(function, &function_indexes, &mut runtime, encoder)?;
        uleb(&mut bodies, body.len());
        bodies.extend(body);
    }
    let exported = function_base + module.functions.len();
    types.extend([0x60, 0, 1, 0x7f]); // exported () -> i32
    uleb(&mut functions, type_base + module.functions.len());
    let mut wrapper = vec![0]; // zero locals
    if let Some(runtime) = &runtime {
        runtime.reset(&mut wrapper);
    }
    wrapper.push(0x10); // call
    uleb(&mut wrapper, function_indexes[&module.entry]);
    // The component ABI uses zero for success. The browser API exposes the Bool.
    wrapper.extend([if component { 0x50 } else { 0xa7 }, 0x0b]); // i64.eqz or i32.wrap_i64; end
    uleb(&mut bodies, wrapper.len());
    bodies.extend(wrapper);
    let mut exports = vec![1, 4];
    exports.extend(b"main");
    exports.push(0); // function export
    uleb(&mut exports, exported);

    let (memory, globals, data) = runtime.map(|runtime| runtime.memory()).unwrap_or_default();
    let target = if component {
        b"wasip3".as_slice()
    } else {
        b"browser".as_slice()
    };
    encoder.compiler.text_entry(
        "a_link_wasm_module",
        &[
            &types, &functions, &memory, &globals, &exports, &bodies, &data, target,
        ],
        &mut crate::no_solver,
    )
}

fn uleb(bytes: &mut Vec<u8>, mut value: usize) {
    while value >= 0x80 {
        bytes.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
}

fn sleb(bytes: &mut Vec<u8>, mut value: i64) {
    loop {
        let low = value as u8 & 0x7f;
        value >>= 7;
        let negative = low & 0x40 != 0;
        if (value == 0 && !negative) || (value == -1 && negative) {
            bytes.push(low);
            return;
        }
        bytes.push(low | 0x80);
    }
}
