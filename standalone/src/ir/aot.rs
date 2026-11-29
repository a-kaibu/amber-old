use super::{Answer, Builtin, Program, Value, ssa};
use std::collections::BTreeMap;

pub(in crate::ir) mod aarch64;
pub(super) mod bounds;
pub(in crate::ir) mod macho;
pub(in crate::ir) mod pe;
mod wasm_code;
mod wide;
mod x86_code;

use x86_code::emit as x86_64;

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

    fn limits(self) -> (i128, i128) {
        match self {
            Self::Word => (i128::from(i64::MIN), i128::from(i64::MAX)),
            Self::Double => (i128::MIN, i128::MAX),
        }
    }

    fn supports(self, value: i128) -> bool {
        let (min, max) = self.limits();
        (min..=max).contains(&value)
    }
}

pub(super) fn elf(module: &ssa::Module, width: Width, compiler: &Program) -> Answer<Vec<u8>> {
    let startup = [
        0x89, 0xc7, // mov edi, eax
        0x83, 0xf7, 0x01, // xor edi, 1 (true exits with status zero)
        0xb8, 60, 0, 0, 0, // mov eax, SYS_exit
        0x0f, 0x05, // syscall
    ];
    let code = x86_64(module, &startup, width)?;
    link_elf(compiler, &code, b"x86_64")
}

fn link_elf(compiler: &Program, code: &[u8], architecture: &[u8]) -> Answer<Vec<u8>> {
    compiler.text_entry(
        "a_link_linux_elf",
        &[code, architecture],
        &mut crate::no_solver,
    )
}

pub(super) fn wasm(
    module: &ssa::Module,
    component: bool,
    arbitrary: bool,
    compiler: &Program,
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
        let body = wasm_code::emit(function, &function_indexes, &mut runtime)?;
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
    compiler.text_entry(
        "a_link_wasm_module",
        &[
            &types, &functions, &memory, &globals, &exports, &bodies, &data, target,
        ],
        &mut crate::no_solver,
    )
}

fn wasm_scalar(code: &mut Vec<u8>, op: Builtin) {
    use Builtin::*;
    match op {
        Add => code.push(0x7c), // i64.add
        Sub => code.push(0x7d),
        Mul => code.push(0x7e),
        Neg => code.extend([0x42, 0x7f, 0x7e]), // i64.const -1; i64.mul
        comparison => {
            let instruction = match comparison {
                Not => 0x50, // i64.eqz
                Equal | IntEqual => 0x51,
                Different => 0x52,
                Less => 0x53,
                Greater => 0x55,
                LessEqual => 0x57,
                GreaterEqual => 0x59,
                _ => unreachable!("validated comparison"),
            };
            code.extend([instruction, 0xad]); // i64.extend_i32_u
        }
    }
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
