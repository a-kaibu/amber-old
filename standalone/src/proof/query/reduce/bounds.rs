use super::{Expr, text};
use num_bigint::BigInt;
use num_traits::{Signed, Zero};

// Bound the cost of inspecting nested shapes separately from SMT lowering.
const MAX_DEPTH: usize = 64;

// A normalized String length is nonnegative in every branch that produced it.
pub(super) fn nonnegative(term: &Expr<'_>, lengths: &text::Model) -> bool {
    fn walk(term: &Expr<'_>, lengths: &text::Model, depth: usize) -> bool {
        if depth == MAX_DEPTH {
            return false;
        }
        if let Expr::Atom(atom) = term {
            return lengths.is_length(atom)
                || atom.parse::<BigInt>().is_ok_and(|n| !n.is_negative());
        }
        match term.prefix() {
            Ok(("+" | "*", [left, right])) | Ok(("ite", [_, left, right])) => {
                walk(left, lengths, depth + 1) && walk(right, lengths, depth + 1)
            }
            _ => false,
        }
    }
    walk(term, lengths, 0)
}

struct Range {
    low: BigInt,
    high: BigInt,
}

impl Range {
    fn exact(value: impl Into<BigInt>) -> Self {
        let value = value.into();
        Self {
            low: value.clone(),
            high: value,
        }
    }

    fn sum(self, other: Self) -> Self {
        Self {
            low: self.low + other.low,
            high: self.high + other.high,
        }
    }

    fn union(self, other: Self) -> Self {
        Self {
            low: self.low.min(other.low),
            high: self.high.max(other.high),
        }
    }
}

// The emitter checks the types of operands and emits their evaluation safety
// separately. These are bounds on the values of well-typed SMT expressions.
pub(super) fn comparison(operator: &str, args: &[Expr<'_>]) -> Option<bool> {
    let [left, right] = args else { return None };
    if !matches!(operator, "=" | "distinct" | "<" | "<=" | ">" | ">=") {
        return None;
    }
    let (left_base, left_offset) = offset(left);
    let (right_base, right_offset) = offset(right);
    let (left, right) = if left_base == right_base {
        (Range::exact(left_offset), Range::exact(right_offset))
    } else {
        (integer(left, MAX_DEPTH)?, integer(right, MAX_DEPTH)?)
    };
    if matches!(operator, "=" | "distinct") {
        if left.high < right.low || right.high < left.low {
            return Some(operator == "distinct");
        }
        if left.low == left.high && left.low == right.low && right.low == right.high {
            return Some(operator == "=");
        }
        return None;
    }
    let (left, right, strict) = match operator {
        "<" => (left, right, true),
        "<=" => (left, right, false),
        ">" => (right, left, true),
        ">=" => (right, left, false),
        _ => return None,
    };
    let before = left.high < right.low || (!strict && left.high == right.low);
    let after = left.low > right.high || (strict && left.low == right.high);
    if before {
        Some(true)
    } else if after {
        Some(false)
    } else {
        None
    }
}

fn offset<'a, 'source>(term: &'a Expr<'source>) -> (&'a Expr<'source>, BigInt) {
    if let Ok(("+", [base, Expr::Atom(literal)])) = term.prefix()
        && let Ok(value) = literal.parse()
    {
        return (base, value);
    }
    (term, BigInt::ZERO)
}

fn integer(term: &Expr<'_>, depth: usize) -> Option<Range> {
    let depth = depth.checked_sub(1)?;
    if let Expr::Atom(literal) = term {
        return Some(Range::exact(literal.parse::<BigInt>().ok()?));
    }
    match term.prefix().ok()? {
        ("mod", [_, Expr::Atom(literal)]) => {
            let modulus = literal.parse::<BigInt>().ok()?.abs();
            (!modulus.is_zero()).then(|| Range {
                low: BigInt::ZERO,
                high: modulus - 1,
            })
        }
        ("div", [encoded, Expr::Atom("2")]) => {
            let ("str.len", [value]) = encoded.prefix().ok()? else {
                return None;
            };
            byte_length(value, depth)
        }
        ("+", [left, right]) => Some(integer(left, depth)?.sum(integer(right, depth)?)),
        ("-", [arg]) => {
            let range = integer(arg, depth)?;
            Some(Range {
                low: -range.high,
                high: -range.low,
            })
        }
        ("ite", [_, yes, no]) => Some(integer(yes, depth)?.union(integer(no, depth)?)),
        _ => None,
    }
}

pub(super) fn slice_span(first: &Expr<'_>, last: &Expr<'_>) -> Option<usize> {
    let (first, first_offset) = offset(first);
    let (last, last_offset) = offset(last);
    let distance = if first == last {
        last_offset - first_offset
    } else {
        integer(last, MAX_DEPTH)?.high + last_offset - integer(first, MAX_DEPTH)?.low - first_offset
    };
    usize::try_from(distance.max(BigInt::ZERO)).ok()
}

fn byte_length(term: &Expr<'_>, depth: usize) -> Option<Range> {
    let depth = depth.checked_sub(1)?;
    if let Expr::Atom(literal) = term {
        return Some(Range::exact(text::decode(literal)?.len()));
    }
    if let Some((subject, first, last)) = text::slice_arguments(term) {
        let size = byte_length(subject, depth)?;
        let start = integer(first, depth)?;
        let end = integer(last, depth)?;
        if start.low.is_negative() || end.high > size.low {
            return None;
        }
        if let Ok(("+", [base, Expr::Atom("1")])) = last.prefix()
            && base == first
        {
            return Some(Range::exact(1));
        }
        if start.high <= end.low {
            return Some(Range {
                low: end.low - start.high,
                high: end.high - start.low,
            });
        }
        return None;
    }
    match term.prefix().ok()? {
        ("str.++", [left, right]) => {
            Some(byte_length(left, depth)?.sum(byte_length(right, depth)?))
        }
        ("ite", [_, yes, no]) => Some(byte_length(yes, depth)?.union(byte_length(no, depth)?)),
        _ => None,
    }
}
