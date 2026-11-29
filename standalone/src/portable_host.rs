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
