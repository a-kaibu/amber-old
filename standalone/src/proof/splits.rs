use super::{Query, Row, Sort, cuts, parse_decimal};
use num_bigint::BigInt;
use num_traits::One;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(super) const MAX_NODES: usize = 4096;
pub(super) const MAX_DEPTH: usize = 24;

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Case {
    Cut {
        proof: cuts::Proof,
    },
    Split {
        variable: String,
        midpoint: String,
        at_most: Box<Case>,
        above: Box<Case>,
    },
}

pub(super) fn bounds(variable: &str, midpoint: &BigInt) -> [Row; 2] {
    // For an integer x, x <= k and x >= k + 1 cover every possible value.
    [
        Row {
            coefficients: BTreeMap::from([(variable.to_owned(), BigInt::one())]),
            bound: midpoint.clone(),
        },
        Row {
            coefficients: BTreeMap::from([(variable.to_owned(), -BigInt::one())]),
            bound: -midpoint - 1,
        },
    ]
}

pub(super) fn check(query: &Query, cases: &[Case]) -> bool {
    if query.branches.len() != cases.len() {
        return false;
    }
    let mut checker = Checker {
        variables: &query.variables,
        nodes: MAX_NODES,
        steps: cuts::MAX_STEPS,
    };
    query
        .branches
        .iter()
        .zip(cases)
        .all(|(branch, case)| checker.case(&mut branch.clone(), case, 0))
}

struct Checker<'a> {
    variables: &'a BTreeMap<String, Sort>,
    nodes: usize,
    steps: usize,
}

impl Checker<'_> {
    fn case(&mut self, rows: &mut Vec<Row>, case: &Case, depth: usize) -> bool {
        if self.nodes == 0 || depth > MAX_DEPTH {
            return false;
        }
        self.nodes -= 1;
        match case {
            Case::Cut { proof } => cuts::check_branch(rows, proof, &mut self.steps),
            Case::Split {
                variable,
                midpoint,
                at_most,
                above,
            } => {
                if !self.variables.contains_key(variable) || midpoint.len() > 4934 {
                    return false;
                }
                let Some(midpoint) =
                    parse_decimal(midpoint).filter(|number| number.bits() <= cuts::MAX_BITS)
                else {
                    return false;
                };
                for (row, child) in bounds(variable, &midpoint)
                    .into_iter()
                    .zip([at_most, above])
                {
                    rows.push(row);
                    let checked = self.case(rows, child, depth + 1);
                    rows.pop();
                    if !checked {
                        return false;
                    }
                }
                true
            }
        }
    }
}
