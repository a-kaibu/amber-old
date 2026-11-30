use crate::ir::{Answer, Program};
use num_bigint::BigInt;

const BITS: &[u8] = include_bytes!("../seed/portable_bits.ir");

thread_local! {
    static LIBRARY: Answer<Program> = Program::read(BITS);
}

pub fn math_bits(module: &str, symbol: &str) -> Option<&'static str> {
    if module != "math/bits" {
        return None;
    }
    match symbol {
        "OnesCount64" => Some("a_ones_count_64"),
        "LeadingZeros64" => Some("a_leading_zeros_64"),
        "TrailingZeros64" => Some("a_trailing_zeros_64"),
        "Len64" => Some("a_len_64"),
        _ => None,
    }
}

pub fn run(entry: &str, arguments: Vec<BigInt>) -> Answer<BigInt> {
    LIBRARY.with(|library| {
        let library = library.as_ref().map_err(String::clone)?;
        library.integer_entry(entry, arguments)
    })
}

pub(crate) fn link_symbol(name: &str) -> String {
    format!("$portable.{name}")
}

pub(crate) fn link_declarations() -> Answer<Vec<serde_json::Value>> {
    use serde_json::Value;
    use std::collections::BTreeSet;

    fn namespace(value: &mut Value, symbols: &BTreeSet<String>) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(|item| namespace(item, symbols)),
            Value::String(text) if symbols.contains(text) => *text = link_symbol(text),
            _ => {}
        }
    }

    let mut module: Value = serde_json::from_slice(BITS)
        .map_err(|error| format!("invalid portable math/bits IR: {error}"))?;
    let declarations = module[3]
        .as_array_mut()
        .ok_or("missing portable math/bits declarations")?;
    let symbols = declarations
        .iter()
        .map(|declaration| {
            declaration[1]
                .as_str()
                .map(str::to_owned)
                .ok_or("missing portable math/bits symbol")
        })
        .collect::<Result<_, _>>()?;
    for declaration in declarations.iter_mut() {
        namespace(declaration, &symbols);
    }
    Ok(std::mem::take(declarations))
}
