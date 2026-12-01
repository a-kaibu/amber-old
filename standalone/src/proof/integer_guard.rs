use super::{Row, Sort, check, query, search};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{Signed, Zero};

pub(crate) struct IntegerGuard {
    pub arity: usize,
    pub branches: Vec<Branch>,
    input_types: Vec<Sort>,
}

pub(crate) struct Branch {
    pub ranges: Vec<(i64, i64)>,
    pub rows: Vec<Inequality>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Inequality {
    pub terms: Vec<(usize, i64)>,
    pub bound: i128,
}

impl IntegerGuard {
    pub fn compile(inputs: &[(&str, Sort)], predicate: &str) -> Answer<Self> {
        let declarations = inputs
            .iter()
            .map(|(name, sort)| {
                let kind = match sort {
                    Sort::Int => "Int",
                    Sort::Bool => "Bool",
                };
                format!("(declare-const {name} {kind})\n")
            })
            .collect::<String>();
        let input = |assertion: &str| {
            query::read(format!("{declarations}(assert {assertion})\n(check-sat)\n").as_bytes())
        };
        let query = input(predicate)?;
        if query.variables.len() != inputs.len()
            || inputs
                .iter()
                .any(|(name, sort)| query.variables.get(*name) != Some(sort))
        {
            return Err(
                "E_AOT_ENTRY: expected a linear predicate over the scalar command arguments".into(),
            );
        }
        let outside = inputs
            .iter()
            .filter(|(_, sort)| *sort == Sort::Int)
            .map(|(name, _)| {
                format!("(< {name} (- 9223372036854775808)) (> {name} 9223372036854775807)")
            })
            .collect::<Vec<_>>()
            .join(" ");
        let overflow = input(&format!("(and {predicate} (or false {outside}))"))?;
        if check(&overflow, &search::prove(&overflow)?)? != b"unsat\n" {
            return Err(
                "E_AOT_ENTRY: integer command inputs must fit signed 64-bit integers".into(),
            );
        }

        let mut branches = Vec::new();
        for branch in query.branches {
            let Some(ranges) = ranges_of_branch(inputs, &branch) else {
                continue;
            };
            branches.push(Branch {
                ranges,
                rows: branch
                    .iter()
                    .map(|row| machine_row(inputs, row))
                    .collect::<Answer<_>>()?,
            });
        }
        if branches.is_empty() {
            return Err("E_AOT_ENTRY: empty scalar input domain".into());
        }
        Ok(Self {
            arity: inputs.len(),
            branches,
            input_types: inputs.iter().map(|&(_, sort)| sort).collect(),
        })
    }

    pub fn has_booleans(&self) -> bool {
        self.input_types.contains(&Sort::Bool)
    }

    pub fn input_layout(&self) -> impl Iterator<Item = u8> + '_ {
        self.input_types
            .iter()
            .map(|sort| u8::from(*sort == Sort::Bool))
    }
}

fn ranges_of_branch(inputs: &[(&str, Sort)], branch: &[Row]) -> Option<Vec<(i64, i64)>> {
    let mut bounds: Vec<(BigInt, BigInt)> = inputs
        .iter()
        .map(|(_, sort)| match sort {
            Sort::Bool => (0.into(), 1.into()),
            Sort::Int => (i64::MIN.into(), i64::MAX.into()),
        })
        .collect();
    for _ in 0..inputs.len() {
        let mut changed = false;
        for row in branch {
            let terms = inputs
                .iter()
                .enumerate()
                .filter_map(|(index, &(name, _))| {
                    row.coefficients
                        .get(name)
                        .map(|coefficient| (index, coefficient))
                })
                .collect::<Vec<_>>();
            let minimum = terms
                .iter()
                .map(|&(index, coefficient)| {
                    let (low, high) = &bounds[index];
                    coefficient * if coefficient.is_positive() { low } else { high }
                })
                .collect::<Vec<_>>();
            // Minimize the other terms to obtain a necessary bound on each input.
            let slack = &row.bound - minimum.iter().sum::<BigInt>();
            if slack.is_negative() {
                return None;
            }
            for ((index, coefficient), contribution) in terms.into_iter().zip(minimum) {
                let residual = &slack + contribution;
                let (low, high) = &mut bounds[index];
                if coefficient.is_positive() {
                    let upper = residual.div_floor(coefficient);
                    if upper < *high {
                        *high = upper;
                        changed = true;
                    }
                } else {
                    let lower = residual.div_ceil(coefficient);
                    if lower > *low {
                        *low = lower;
                        changed = true;
                    }
                }
                if *low > *high {
                    return None;
                }
            }
        }
        if !changed {
            break;
        }
    }
    bounds
        .into_iter()
        .map(|(minimum, maximum)| {
            Some((i64::try_from(minimum).ok()?, i64::try_from(maximum).ok()?))
        })
        .collect()
}

fn machine_row(inputs: &[(&str, Sort)], row: &Row) -> Answer<Inequality> {
    let terms = inputs
        .iter()
        .enumerate()
        .filter_map(|(index, &(name, _))| row.coefficients.get(name).map(|value| (index, value)));
    let mut absolute = BigInt::zero();
    let terms = terms
        .map(|(index, value)| {
            absolute += value.abs();
            let coefficient = i64::try_from(value)
                .map_err(|_| "E_AOT_ENTRY: integer guard coefficient is too wide")?;
            Ok::<_, String>((index, coefficient))
        })
        .collect::<Answer<_>>()?;
    // Every intermediate sum is bounded by this absolute sum, even on rejected inputs.
    if (absolute << 63usize) > BigInt::from(i128::MAX) {
        return Err("E_AOT_ENTRY: integer guard arithmetic is too wide".into());
    }
    let bound =
        i128::try_from(&row.bound).map_err(|_| "E_AOT_ENTRY: integer guard bound is too wide")?;
    Ok(Inequality { terms, bound })
}
