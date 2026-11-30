use super::{BRANCH_LIMIT, Branch, Choices, ROW_LIMIT, Row};
use num_bigint::BigInt;
use num_traits::{One, Zero};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(super) enum Operand {
    Constant(BigInt),
    Symbol(String),
}

impl Operand {
    fn value<'a>(&'a self, witness: &'a BTreeMap<String, BigInt>) -> Option<&'a BigInt> {
        match self {
            Self::Constant(value) => Some(value),
            Self::Symbol(name) => witness.get(name),
        }
    }
}

pub(super) struct Cell {
    pub source: (String, String),
    pub dividend: Operand,
    pub divisor: Operand,
    pub quotient: String,
    pub remainder: String,
    pub product: String,
}

impl Cell {
    fn exact(&self, witness: &BTreeMap<String, BigInt>) -> Option<(BigInt, BigInt, BigInt)> {
        let value = self.dividend.value(witness)?;
        let divisor = self.divisor.value(witness)?;
        if divisor.is_zero() {
            return Some((
                witness.get(&self.quotient)?.clone(),
                witness.get(&self.remainder)?.clone(),
                BigInt::zero(),
            ));
        }
        let (quotient, remainder) = crate::value::euclidean_division(value, divisor).ok()?;
        let product = &quotient * divisor;
        Some((quotient, remainder, product))
    }

    pub(super) fn admits(&self, witness: &BTreeMap<String, BigInt>) -> bool {
        let Some((quotient, remainder, product)) = self.exact(witness) else {
            return false;
        };
        witness.get(&self.quotient) == Some(&quotient)
            && witness.get(&self.remainder) == Some(&remainder)
            && witness.get(&self.product) == Some(&product)
    }

    pub(super) fn complete(&self, witness: &mut BTreeMap<String, BigInt>) -> bool {
        let Some((quotient, remainder, product)) = self.exact(witness) else {
            return false;
        };
        witness.insert(self.quotient.clone(), quotient);
        witness.insert(self.remainder.clone(), remainder);
        witness.insert(self.product.clone(), product);
        true
    }
}

// Expand small ranges only when the linear guards establish a bound on a factor.
// Every added equation is linear in the other factor and follows from that range.
pub(super) fn specialize(mut branches: Choices, cells: &[Cell]) -> Choices {
    for cell in cells {
        let Operand::Symbol(divisor) = &cell.divisor else {
            continue;
        };
        let mut capacity = BRANCH_LIMIT.saturating_sub(branches.len());
        branches = branches
            .into_iter()
            .flat_map(|branch| {
                let divisor_range = range(&branch, divisor);
                let quotient_range = range(&branch, &cell.quotient);
                let selected = match (divisor_range, quotient_range) {
                    (Some(left), Some(right)) if right.1 < left.1 => {
                        Some((right, &cell.quotient, divisor))
                    }
                    (Some(left), _) => Some((left, divisor, &cell.quotient)),
                    (_, Some(right)) => Some((right, &cell.quotient, divisor)),
                    _ => None,
                };
                let Some(((start, count), factor, other)) = selected else {
                    return vec![branch];
                };
                if count - 1 > capacity || branch.len() > ROW_LIMIT - 4 {
                    return vec![branch];
                }
                capacity -= count - 1;
                (0..count)
                    .map(|offset| {
                        let constant = &start + offset;
                        specialize_branch(&branch, factor, other, &cell.product, constant)
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    branches
}

fn specialize_branch(
    branch: &Branch,
    factor: &String,
    other: &String,
    product: &String,
    constant: BigInt,
) -> Branch {
    let mut exact = branch
        .iter()
        .cloned()
        .filter_map(|mut row| {
            if let Some(coefficient) = row.coefficients.remove(factor) {
                row.bound -= coefficient * &constant;
            }
            if let Some(coefficient) = row.coefficients.remove(product) {
                let updated = row.coefficients.entry(other.clone()).or_default();
                *updated += coefficient * &constant;
                if updated.is_zero() {
                    row.coefficients.remove(other);
                }
            }
            if row.coefficients.is_empty() && row.bound >= BigInt::zero() {
                return None;
            }
            Some(row.tighten())
        })
        .collect::<Vec<_>>();
    exact.extend(equality([(factor, BigInt::one())], constant.clone()));
    exact.extend(equality(
        [(product, BigInt::one()), (other, -constant)],
        BigInt::zero(),
    ));
    exact.sort_unstable();
    exact.dedup();
    exact
}

fn equality<const N: usize>(terms: [(&String, BigInt); N], bound: BigInt) -> [Row; 2] {
    let row = Row {
        coefficients: terms
            .into_iter()
            .filter(|(_, coefficient)| !coefficient.is_zero())
            .map(|(name, coefficient)| (name.clone(), coefficient))
            .collect(),
        bound,
    };
    let inverse = row.scaled(&(-BigInt::one()));
    [row, inverse]
}

fn range(branch: &Branch, target: &str) -> Option<(BigInt, usize)> {
    let mut least: Option<BigInt> = None;
    let mut most: Option<&BigInt> = None;
    for row in branch {
        if row.coefficients.len() != 1 {
            continue;
        }
        let Some(scale) = row.coefficients.get(target) else {
            continue;
        };
        if scale.is_one() {
            most = Some(most.map_or(&row.bound, |previous| previous.min(&row.bound)));
        } else if scale == &(-BigInt::one()) {
            let lower = -&row.bound;
            least =
                Some(least.map_or_else(|| lower.clone(), |previous| previous.max(lower.clone())));
        }
    }
    let least = least?;
    let width = usize::try_from(most? - &least).ok()?;
    (width < 8).then_some((least, width + 1))
}
