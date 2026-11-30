use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, ToPrimitive, Zero};
use std::rc::Rc;

use crate::text;

pub type Solver<'a> = dyn FnMut(&[u8]) -> Result<Vec<u8>, String> + 'a;
pub(crate) const NATIVE_LIMB_BITS: u32 = 30;
pub(crate) const NATIVE_LIMB_MASK: u32 = (1 << NATIVE_LIMB_BITS) - 1;

pub(crate) fn euclidean_division(
    dividend: &BigInt,
    divisor: &BigInt,
) -> crate::ir::Answer<(BigInt, BigInt)> {
    if divisor.is_zero() {
        return Err("E_DIVISION: zero divisor".into());
    }
    let (quotient, remainder) = dividend.div_mod_floor(&divisor.abs());
    let quotient = if divisor.is_negative() {
        -quotient
    } else {
        quotient
    };
    Ok((quotient, remainder))
}

pub(crate) fn checked_octet(value: &BigInt) -> crate::ir::Answer<u8> {
    u8::try_from(value).map_err(|_| "E_OCTET_RANGE: byte value must be in 0 through 255".into())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Kind {
    Bool,
    Int,
    Text,
    Record(usize),
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub enum Value {
    Bool(bool),
    Int(Rc<BigInt>),
    Text(Rc<[u8]>),
    Record(Rc<[Value]>),
}

impl Value {
    pub fn integer(value: impl Into<BigInt>) -> Self {
        Self::Int(Rc::new(value.into()))
    }

    pub fn text(value: impl AsRef<[u8]>) -> Self {
        Self::Text(Rc::from(value.as_ref()))
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(value) => value,
            _ => unreachable!("verified text operand"),
        }
    }

    fn int(&self) -> &BigInt {
        match self {
            Self::Int(value) => value,
            _ => unreachable!("verified integer operand"),
        }
    }

    pub fn boolean(&self) -> bool {
        match self {
            Self::Bool(value) => *value,
            _ => unreachable!("verified boolean operand"),
        }
    }

    fn equal(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Text(left), Self::Text(right)) => left == right,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            _ => unreachable!("verified scalar operands"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Builtin {
    Byte,
    Octet,
    Concat,
    TextEqual,
    Fail,
    Length,
    Literal,
    Quote,
    Slice,
    Solve,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Less,
    IntEqual,
    Format,
    LessEqual,
    Greater,
    GreaterEqual,
    Equal,
    Different,
    Neg,
    Not,
    LimbLow,
    LimbHigh,
    BoolAnd,
    BoolOr,
}

impl Builtin {
    pub fn named(name: &str) -> Option<Self> {
        use Builtin::*;
        Some(match name {
            "Byte" => Byte,
            "Octet" => Octet,
            "Concat" => Concat,
            "TextEqual" => TextEqual,
            "Fail" => Fail,
            "Length" => Length,
            "Literal" => Literal,
            "Quote" => Quote,
            "Slice" => Slice,
            "Solve" => Solve,
            "Add" => Add,
            "Sub" => Sub,
            "Mul" => Mul,
            "Less" => Less,
            "IntEqual" => IntEqual,
            "Format" => Format,
            _ => return None,
        })
    }

    pub fn operator(name: &str, arity: usize) -> Option<Self> {
        use Builtin::*;
        Some(match (name, arity) {
            ("+", 2) => Add,
            ("-", 2) => Sub,
            ("*", 2) => Mul,
            ("/", 2) => Div,
            ("%", 2) => Mod,
            ("-", 1) => Neg,
            ("!", 1) => Not,
            ("<", 2) => Less,
            ("<=", 2) => LessEqual,
            (">", 2) => Greater,
            (">=", 2) => GreaterEqual,
            ("==", 2) => Equal,
            ("!=", 2) => Different,
            _ => return None,
        })
    }

    pub fn output(self, inputs: &[Kind]) -> Option<Kind> {
        use Builtin::*;
        use Kind::{Bool, Int, Text};
        let (expected, output): (&[Kind], Kind) = match self {
            Byte => (&[Text, Int], Int),
            Octet => (&[Int], Text),
            Concat => (&[Text, Text], Text),
            TextEqual => (&[Text, Text], Bool),
            Fail | Quote | Solve => (&[Text], Text),
            Length => (&[Text], Int),
            Literal => (&[Text, Int], Text),
            Slice => (&[Text, Int, Int], Text),
            Add | Sub | Mul | Div | Mod => (&[Int, Int], Int),
            Neg | LimbLow | LimbHigh => (&[Int], Int),
            Not => (&[Bool], Bool),
            BoolAnd | BoolOr => (&[Bool, Bool], Bool),
            Less | LessEqual | Greater | GreaterEqual | IntEqual => (&[Int, Int], Bool),
            Format => (&[Int], Text),
            Equal | Different => {
                return match inputs {
                    [left @ (Int | Bool | Text), right] if left == right => Some(Bool),
                    _ => None,
                };
            }
        };
        (inputs == expected).then_some(output)
    }

    pub fn run(self, args: &[Value], solve: &mut Solver<'_>) -> Result<Value, String> {
        use Builtin::*;
        let value = match self {
            Byte => Value::integer(
                args[1]
                    .int()
                    .to_usize()
                    .and_then(|offset| args[0].bytes().get(offset))
                    .map_or(-1, |&byte| i32::from(byte)),
            ),
            Octet => Value::Text([checked_octet(args[0].int())?].into()),
            Concat => {
                let left = args[0].bytes();
                let right = args[1].bytes();
                let mut bytes = Vec::with_capacity(left.len() + right.len());
                bytes.extend_from_slice(left);
                bytes.extend_from_slice(right);
                Value::Text(bytes.into())
            }
            TextEqual | IntEqual | Equal => Value::Bool(args[0].equal(&args[1])),
            Different => Value::Bool(!args[0].equal(&args[1])),
            Fail => return Err(String::from_utf8_lossy(args[0].bytes()).into_owned()),
            Length => Value::integer(args[0].bytes().len()),
            Literal => {
                let bytes = text::unquote(args[0].bytes())
                    .ok_or_else(|| format!("byte {}: invalid string literal", args[1].int()))?;
                Value::text(text::quote(&bytes, true))
            }
            Quote => Value::text(text::quote(args[0].bytes(), false)),
            Slice => {
                let begin = args[1].int().to_usize();
                let end = args[2].int().to_usize();
                let bytes = begin
                    .zip(end)
                    .and_then(|(begin, end)| args[0].bytes().get(begin..end));
                Value::text(bytes.ok_or("string index out of bounds")?)
            }
            Solve => Value::Text(solve(args[0].bytes())?.into()),
            Add => Value::integer(args[0].int() + args[1].int()),
            Sub => Value::integer(args[0].int() - args[1].int()),
            Mul => Value::integer(args[0].int() * args[1].int()),
            Div | Mod => {
                let (quotient, remainder) = euclidean_division(args[0].int(), args[1].int())?;
                Value::integer(if self == Div { quotient } else { remainder })
            }
            Neg => Value::integer(-args[0].int()),
            Not => Value::Bool(!args[0].boolean()),
            LimbLow => Value::integer(args[0].int() & BigInt::from(NATIVE_LIMB_MASK)),
            LimbHigh => Value::integer(args[0].int() >> NATIVE_LIMB_BITS),
            BoolAnd => Value::Bool(args[0].boolean() && args[1].boolean()),
            BoolOr => Value::Bool(args[0].boolean() || args[1].boolean()),
            Less => Value::Bool(args[0].int() < args[1].int()),
            LessEqual => Value::Bool(args[0].int() <= args[1].int()),
            Greater => Value::Bool(args[0].int() > args[1].int()),
            GreaterEqual => Value::Bool(args[0].int() >= args[1].int()),
            Format => Value::text(args[0].int().to_string()),
        };
        Ok(value)
    }
}
