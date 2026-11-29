use super::{Answer, Builtin, sleb, uleb, wasm_scalar};
use crate::wasm_format::{section, unsigned};
use num_bigint::{BigInt, Sign};
use std::collections::BTreeMap;

const TEMPLATE: &[u8] = include_bytes!("wide/integers.wasm");
const BASE: usize = 8;
const PAGE: usize = 65536;

#[derive(Default)]
pub(super) struct Entries {
    pub(super) count: usize,
    pub(super) data: &'static [u8],
}

pub(super) struct Wide {
    pub(super) types: Entries,
    pub(super) functions: Entries,
    pub(super) bodies: Entries,
    helpers: BTreeMap<&'static str, usize>,
    positions: BTreeMap<BigInt, i64>,
    constants: Vec<u8>,
}

impl Wide {
    pub(super) fn load() -> Answer<Self> {
        let mut runtime = Self {
            types: Entries::default(),
            functions: Entries::default(),
            bodies: Entries::default(),
            helpers: BTreeMap::new(),
            positions: BTreeMap::new(),
            constants: Vec::new(),
        };
        let mut sections = TEMPLATE
            .strip_prefix(b"\0asm\x01\0\0\0")
            .ok_or("invalid arithmetic runtime header")?;
        while !sections.is_empty() {
            let (id, data) = section(&mut sections).ok_or("invalid arithmetic runtime section")?;
            match id {
                1 => runtime.types = entries(data)?,
                3 => runtime.functions = entries(data)?,
                7 => runtime.helpers = exports(data)?,
                10 => runtime.bodies = entries(data)?,
                0 | 5 | 6 => {}
                _ => return Err("unexpected arithmetic runtime section".into()),
            }
        }
        if runtime.functions.count != runtime.bodies.count
            || ["add", "sub", "mul", "neg", "compare", "equal"]
                .iter()
                .any(|name| {
                    runtime
                        .helpers
                        .get(name)
                        .is_none_or(|index| *index >= runtime.functions.count)
                })
        {
            return Err("arithmetic runtime helper is missing or invalid".into());
        }
        Ok(runtime)
    }

    pub(super) fn constant(&mut self, number: &BigInt) -> Answer<i64> {
        if let Some(&address) = self.positions.get(number) {
            return Ok(address);
        }
        let (sign, words) = number.to_u32_digits();
        let length = u32::try_from(words.len()).map_err(|_| "integer has too many limbs")?;
        let position = BASE + self.constants.len();
        let end = position
            .checked_add(8)
            .and_then(|position| position.checked_add(words.len() * 4))
            .filter(|end| *end < 0x7fff0000)
            .ok_or("Wasm integer constants exceed the memory limit")?;
        self.constants.reserve(end - position);
        self.constants.extend(length.to_le_bytes());
        self.constants
            .extend(u32::from(sign == Sign::Minus).to_le_bytes());
        self.constants
            .extend(words.into_iter().flat_map(u32::to_le_bytes));
        let address = position as i64;
        self.positions.insert(number.clone(), address);
        Ok(address)
    }

    pub(super) fn operation(&self, code: &mut Vec<u8>, operation: Builtin) {
        use Builtin::*;
        let (target, after): (&str, &[u8]) = match operation {
            Add => ("add", &[]),
            Sub => ("sub", &[]),
            Mul => ("mul", &[]),
            Neg => ("neg", &[]),
            Equal | IntEqual => ("equal", &[0xad]),
            Different => ("equal", &[0x45, 0xad]),
            Less => ("compare", &[0x41, 0, 0x48, 0xad]), // i32.const 0; i32.lt_s; i64.extend_i32_u
            LessEqual => ("compare", &[0x41, 0, 0x4c, 0xad]),
            Greater => ("compare", &[0x41, 0, 0x4a, 0xad]),
            GreaterEqual => ("compare", &[0x41, 0, 0x4e, 0xad]),
            Not => return wasm_scalar(code, operation),
            _ => unreachable!("validated arbitrary-precision operation"),
        };
        code.push(0x10); // call
        uleb(code, self.helpers[target]);
        code.extend_from_slice(after);
    }

    pub(super) fn memory(&self) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let heap = self.heap();
        let mut memory = vec![1, 0]; // one memory, no declared maximum
        uleb(&mut memory, heap.div_ceil(PAGE));
        let mut globals = vec![1, 0x7f, 1, 0x41]; // one mutable i32 allocation cursor
        sleb(&mut globals, heap as i64);
        globals.push(0x0b);
        let mut data = vec![1, 0, 0x41, BASE as u8, 0x0b]; // active data segment at BASE
        uleb(&mut data, self.constants.len());
        data.extend_from_slice(&self.constants);
        (memory, globals, data)
    }

    pub(super) fn reset(&self, code: &mut Vec<u8>) {
        code.push(0x41); // i32.const
        sleb(code, self.heap() as i64);
        code.extend([0x24, 0]); // global.set 0
    }

    fn heap(&self) -> usize {
        BASE + self.constants.len()
    }
}

fn entries(mut data: &'static [u8]) -> Answer<Entries> {
    Ok(Entries {
        count: unsigned(&mut data).ok_or("invalid arithmetic runtime vector count")? as usize,
        data,
    })
}

fn exports(mut data: &'static [u8]) -> Answer<BTreeMap<&'static str, usize>> {
    let count = unsigned(&mut data).ok_or("invalid arithmetic runtime export count")?;
    let mut result = BTreeMap::new();
    for _ in 0..count {
        let len = unsigned(&mut data).ok_or("invalid arithmetic helper name length")?;
        let (name, rest) = data
            .split_at_checked(len as usize)
            .ok_or("invalid arithmetic helper name")?;
        data = rest
            .strip_prefix(&[0])
            .ok_or("arithmetic helper must export a function")?;
        let function =
            unsigned(&mut data).ok_or("invalid arithmetic helper function index")? as usize;
        let name = std::str::from_utf8(name).map_err(|_| "arithmetic helper name is not UTF-8")?;
        if result.insert(name, function).is_some() {
            return Err("duplicate arithmetic helper export".into());
        }
    }
    if !data.is_empty() {
        return Err("unexpected bytes after arithmetic helper exports".into());
    }
    Ok(result)
}
