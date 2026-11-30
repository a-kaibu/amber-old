use super::{Builtin, Id, Range};

#[derive(Clone, Copy)]
pub(super) enum Predicate {
    Negate(Id),
    Compare(Builtin, [Id; 2]),
}

impl Predicate {
    pub(super) fn from_primitive(operation: Builtin, arguments: &[Id]) -> Option<Self> {
        use Builtin::*;
        match (operation, arguments) {
            (Not, [id]) => Some(Self::Negate(*id)),
            (Less | LessEqual | Greater | GreaterEqual | Equal | IntEqual | Different, [a, b]) => {
                Some(Self::Compare(operation, [*a, *b]))
            }
            _ => None,
        }
    }
}

pub(super) fn restrict(
    operation: Builtin,
    [left, right]: [Range; 2],
    same_operand: bool,
    truth: bool,
) -> Vec<[Range; 2]> {
    use Builtin::*;
    if same_operand {
        let equal = matches!(operation, LessEqual | GreaterEqual | Equal | IntEqual);
        return if equal == truth {
            vec![[left, right]]
        } else {
            vec![]
        };
    }
    match (operation, truth) {
        (Less, true) | (GreaterEqual, false) => ordered(left, right, 1).into_iter().collect(),
        (LessEqual, true) | (Greater, false) => ordered(left, right, 0).into_iter().collect(),
        (Greater, true) | (LessEqual, false) => reversed(left, right, 1).into_iter().collect(),
        (GreaterEqual, true) | (Less, false) => reversed(left, right, 0).into_iter().collect(),
        (Equal | IntEqual, true) | (Different, false) => {
            let shared = Range {
                low: left.low.max(right.low),
                high: left.high.min(right.high),
            };
            if shared.low <= shared.high {
                vec![[shared.clone(), shared]]
            } else {
                vec![]
            }
        }
        (Equal | IntEqual, false) | (Different, true) => {
            let lower = ordered(left.clone(), right.clone(), 1);
            let higher = reversed(left.clone(), right.clone(), 1);
            // Keep a hole around a known value, for example a checked divisor
            // that excludes zero. Splitting two variable intervals would
            // duplicate work without retaining their ordering in the domain.
            if left.low != left.high
                && right.low != right.high
                && lower.is_some()
                && higher.is_some()
            {
                vec![[left, right]]
            } else {
                lower.into_iter().chain(higher).collect()
            }
        }
        _ => unreachable!("only comparisons produce integer branch facts"),
    }
}

// For left + distance <= right, each bound tightened here is necessary even
// when the two resulting intervals no longer describe their correlation.
fn ordered(mut left: Range, mut right: Range, distance: u8) -> Option<[Range; 2]> {
    left.high = left.high.min(&right.high - distance);
    right.low = right.low.max(&left.low + distance);
    (left.low <= left.high && right.low <= right.high).then_some([left, right])
}

fn reversed(left: Range, right: Range, distance: u8) -> Option<[Range; 2]> {
    ordered(right, left, distance).map(|[right, left]| [left, right])
}
