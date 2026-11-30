use super::{IntegerProjection, Projection, Row};
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed};
use std::collections::BTreeMap;

struct Bound {
    limit: BigInt,
    reference: usize,
}

pub(super) fn contradiction(
    rows: &[Row],
    projection: &mut IntegerProjection,
    budget: &mut usize,
) -> Option<usize> {
    let mut known = BTreeMap::<(&str, bool), Bound>::new();
    for _ in 0..8 {
        let mut changed = false;
        for (index, row) in rows.iter().enumerate() {
            if row.coefficients.is_empty() && row.bound.is_negative() {
                return Some(index);
            }
            for (target, coefficient) in &row.coefficients {
                let positive = coefficient.is_positive();
                let Some(others) = row
                    .coefficients
                    .iter()
                    .filter(|(name, _)| *name != target)
                    .map(|(name, factor)| {
                        let sign = !factor.is_positive();
                        known
                            .get(&(name.as_str(), sign))
                            .map(|bound| (name, sign, factor, bound))
                    })
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                let available = others
                    .iter()
                    .fold(row.bound.clone(), |total, (_, _, factor, bound)| {
                        total + factor.abs() * &bound.limit
                    });
                let limit = available.div_floor(&coefficient.abs());
                let key = (target.as_str(), positive);
                if known.get(&key).is_some_and(|old| old.limit <= limit) {
                    continue;
                }

                // Cancel every other variable with a proved unit bound.
                let mut reduced = row.clone();
                let mut reference = index;
                for (name, sign, _, bound) in others {
                    let scale = reduced.coefficients[name].abs();
                    reduced = reduced
                        .add(&unit(name, sign, &bound.limit), &scale)
                        .tighten();
                    *budget = budget.checked_sub(1)?;
                    reference =
                        projection.add(&reference, &bound.reference, &BigInt::one(), &scale);
                }
                if !reduced.coefficients[target].abs().is_one() {
                    // Combining a row with itself permits the checker to round
                    // a single inequality by the coefficient's common factor.
                    reduced = reduced.scaled(&BigInt::from(2)).tighten();
                    *budget = budget.checked_sub(1)?;
                    reference =
                        projection.add(&reference, &reference, &BigInt::one(), &BigInt::one());
                }
                if let Some(opposite) = known.get(&(target.as_str(), !positive))
                    && &reduced.bound + &opposite.limit < BigInt::ZERO
                {
                    *budget = budget.checked_sub(1)?;
                    return Some(projection.add(
                        &reference,
                        &opposite.reference,
                        &BigInt::one(),
                        &BigInt::one(),
                    ));
                }
                known.insert(
                    key,
                    Bound {
                        limit: reduced.bound,
                        reference,
                    },
                );
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    None
}

fn unit(variable: &str, upper: bool, limit: &BigInt) -> Row {
    Row {
        coefficients: BTreeMap::from([(
            variable.to_owned(),
            BigInt::from(if upper { 1 } else { -1 }),
        )]),
        bound: limit.clone(),
    }
}
