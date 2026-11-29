use super::{Answer, Builtin, Value, ssa};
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

pub(super) fn elf(module: &ssa::Module, width: Width) -> Answer<Vec<u8>> {
    let startup = [
        0x89, 0xc7, // mov edi, eax
        0x83, 0xf7, 0x01, // xor edi, 1 (true exits with status zero)
        0xb8, 60, 0, 0, 0, // mov eax, SYS_exit
        0x0f, 0x05, // syscall
    ];
    let code = x86_64(module, &startup, width)?;
    Ok(elf_executable(&code, 62, 4096))
}

fn elf_executable(code: &[u8], machine: u16, page_alignment: u64) -> Vec<u8> {
    const HEADER_SIZE: u64 = 64;
    const PROGRAM_HEADER_SIZE: u64 = 56;
    const IMAGE_BASE: u64 = 0x400000;
    let entry = HEADER_SIZE + 2 * PROGRAM_HEADER_SIZE;
    let size = entry + code.len() as u64;
    let mut elf = Vec::with_capacity(size as usize);
    elf.extend(*b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
    elf.extend(2u16.to_le_bytes()); // ET_EXEC
    elf.extend(machine.to_le_bytes());
    elf.extend(1u32.to_le_bytes()); // EV_CURRENT
    elf.extend((IMAGE_BASE + entry).to_le_bytes());
    elf.extend(HEADER_SIZE.to_le_bytes());
    elf.extend(0u64.to_le_bytes()); // no section header table
    elf.extend(0u32.to_le_bytes());
    elf.extend((HEADER_SIZE as u16).to_le_bytes());
    elf.extend((PROGRAM_HEADER_SIZE as u16).to_le_bytes());
    elf.extend(2u16.to_le_bytes());
    elf.extend([0; 6]);

    elf.extend(1u32.to_le_bytes()); // PT_LOAD
    elf.extend(5u32.to_le_bytes()); // PF_R | PF_X
    for value in [0, IMAGE_BASE, IMAGE_BASE, size, size, page_alignment] {
        elf.extend(value.to_le_bytes());
    }
    elf.extend(0x6474e551u32.to_le_bytes()); // PT_GNU_STACK
    elf.extend(6u32.to_le_bytes()); // PF_R | PF_W
    elf.extend([0; 40]);
    elf.extend(16u64.to_le_bytes());
    debug_assert_eq!(elf.len(), entry as usize);
    elf.extend_from_slice(code);
    elf
}

pub(super) fn wasm(module: &ssa::Module, component: bool, arbitrary: bool) -> Answer<Vec<u8>> {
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

    let mut module = b"\0asm\x01\0\0\0".to_vec();
    wasm_section(&mut module, 1, &types);
    wasm_section(&mut module, 3, &functions);
    let memory = runtime.map(|runtime| runtime.memory());
    if let Some((memory, globals, _)) = &memory {
        wasm_section(&mut module, 5, memory);
        wasm_section(&mut module, 6, globals);
    }
    wasm_section(&mut module, 7, &exports);
    wasm_section(&mut module, 10, &bodies);
    if let Some((_, _, data)) = &memory {
        wasm_section(&mut module, 11, data);
    }
    Ok(if component {
        wasi_component(&module)
    } else {
        module
    })
}

fn wasm_section(output: &mut Vec<u8>, id: u8, bytes: &[u8]) {
    output.push(id);
    uleb(output, bytes.len());
    output.extend_from_slice(bytes);
}

fn wasi_component(core: &[u8]) -> Vec<u8> {
    let mut component = b"\0asm\x0d\0\x01\0".to_vec();
    wasm_section(&mut component, 1, core); // embed one core module
    wasm_section(&mut component, 2, &[1, 0, 0, 0]); // instantiate module 0
    let mut alias = vec![1, 0, 0, 1, 0, 4]; // alias core instance 0's function "main"
    alias.extend(b"main");
    wasm_section(&mut component, 6, &alias);
    // The Preview 3 command exports async func() -> result. The core entry
    // finishes synchronously, so the lift uses the synchronous Canonical ABI.
    wasm_section(&mut component, 7, &[2, 0x6a, 0, 0, 0x43, 0, 0, 0]);
    wasm_section(&mut component, 8, &[1, 0, 0, 0, 0, 1]);
    let mut instance = vec![1, 1, 1, 0, 3]; // one inline instance with one function export
    instance.extend(b"run");
    instance.extend([1, 0]);
    wasm_section(&mut component, 5, &instance);
    let interface = b"wasi:cli/run@0.3.0";
    let mut exports = vec![1, 0];
    uleb(&mut exports, interface.len());
    exports.extend(interface);
    exports.extend([5, 0, 0]); // export instance 0 with its inferred type
    wasm_section(&mut component, 11, &exports);
    component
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
