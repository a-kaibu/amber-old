use super::{Query, Row, parse_decimal};
use num_bigint::BigInt;
use num_traits::Signed;
use serde::{Deserialize, Serialize};

pub(super) const MAX_STEPS: usize = 32_768;
pub(super) const MAX_BITS: u64 = 16_384;
const MAX_ROW_STORAGE: usize = 16 * 1024 * 1024;
// Original constraints are numbered first, then each derived row in order.
pub(super) type Step = [(usize, String); 2];

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    pub steps: Vec<Step>,
    pub contradiction: usize,
}

pub(super) fn check(query: &Query, proofs: &[Proof]) -> bool {
    if query.branches.len() != proofs.len() {
        return false;
    }
    let mut remaining = MAX_STEPS;
    query
        .branches
        .iter()
        .zip(proofs)
        .all(|(branch, proof)| check_branch(branch, proof, &mut remaining))
}

pub(super) fn check_branch(branch: &[Row], proof: &Proof, remaining: &mut usize) -> bool {
    let Some(next) = remaining.checked_sub(proof.steps.len()) else {
        return false;
    };
    *remaining = next;
    let mut rows = branch.to_vec();
    let mut storage = MAX_ROW_STORAGE;
    for [first, second] in &proof.steps {
        let Some((left, left_scale)) = premise(&rows, first) else {
            return false;
        };
        let Some((right, right_scale)) = premise(&rows, second) else {
            return false;
        };
        // A positive combination is valid. After dividing its left side
        // by the coefficient GCD, the left side is still an integer.
        let cut = left.scaled(&left_scale).add(right, &right_scale).tighten();
        if !within_limit(&cut) {
            return false;
        }
        let Some(next) = storage.checked_sub(row_storage(&cut)) else {
            return false;
        };
        storage = next;
        rows.push(cut);
    }
    rows.get(proof.contradiction)
        .is_some_and(|row| row.coefficients.is_empty() && row.bound.is_negative())
}

fn premise<'a>(rows: &'a [Row], (index, weight): &(usize, String)) -> Option<(&'a Row, BigInt)> {
    let row = rows.get(*index).filter(|row| within_limit(row))?;
    // A 16,384-bit integer has at most 4,933 decimal digits.
    if weight.len() > 4933 {
        return None;
    }
    let weight =
        parse_decimal(weight).filter(|weight| weight.is_positive() && weight.bits() <= MAX_BITS)?;
    Some((row, weight))
}

fn within_limit(row: &Row) -> bool {
    row.bound.bits() <= MAX_BITS
        && row
            .coefficients
            .values()
            .all(|value| value.bits() <= MAX_BITS)
}

fn row_storage(row: &Row) -> usize {
    64 + row.bound.bits().div_ceil(8) as usize
        + row
            .coefficients
            .iter()
            .map(|(name, coefficient)| 128 + name.len() + coefficient.bits().div_ceil(8) as usize)
            .sum::<usize>()
}
