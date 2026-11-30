use super::{Query, Row, Sort, cuts, parse_decimal};
use num_bigint::BigInt;
use num_traits::One;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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
    Reuse {
        source: usize,
    },
}

impl Case {
    pub(super) fn nodes(&self) -> usize {
        match self {
            Self::Split { at_most, above, .. } => 1 + at_most.nodes() + above.nodes(),
            _ => 1,
        }
    }
}

pub(super) struct Premises<'a>(Vec<&'a Row>);

impl<'a> Premises<'a> {
    pub(super) fn collect(branch: &'a [Row], case: &Case) -> Option<Self> {
        let mut used = BTreeSet::new();
        collect_inputs(case, branch.len(), &mut used)
            .then(|| Self(used.into_iter().map(|index| &branch[index]).collect()))
    }

    pub(super) fn implied_by(&self, limits: &Limits<'_>) -> bool {
        self.0.iter().all(|premise| {
            limits
                .get(&premise.coefficients)
                .is_some_and(|limit| *limit <= &premise.bound)
        })
    }
}

pub(super) type Limits<'a> = BTreeMap<&'a BTreeMap<String, BigInt>, &'a BigInt>;

pub(super) fn branch_limits(branch: &[Row]) -> Limits<'_> {
    let mut limits = Limits::new();
    for row in branch {
        limits
            .entry(&row.coefficients)
            .and_modify(|bound| *bound = (*bound).min(&row.bound))
            .or_insert(&row.bound);
    }
    limits
}

fn collect_inputs(case: &Case, input_len: usize, used: &mut BTreeSet<usize>) -> bool {
    match case {
        Case::Cut { proof } => {
            used.extend(
                proof
                    .steps
                    .iter()
                    .flatten()
                    .map(|(index, _)| *index)
                    .chain(std::iter::once(proof.contradiction))
                    .filter(|index| *index < input_len),
            );
            true
        }
        Case::Split { at_most, above, .. } => {
            collect_inputs(at_most, input_len, used) && collect_inputs(above, input_len, used)
        }
        Case::Reuse { .. } => false,
    }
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
    let mut explicit: Vec<Option<Premises<'_>>> = Vec::with_capacity(cases.len());
    for (branch, case) in query.branches.iter().zip(cases) {
        if matches!(case, Case::Reuse { .. }) {
            explicit.push(None);
        } else {
            if !checker.case(&mut branch.clone(), case, 0) {
                return false;
            }
            let Some(premises) = Premises::collect(branch, case) else {
                return false;
            };
            explicit.push(Some(premises));
        }
    }
    for (branch, case) in query.branches.iter().zip(cases) {
        if let Case::Reuse { source } = case {
            // A checked contradiction is valid under stronger premises.
            // References point directly to explicit proofs, never to reuse.
            let Some(premises) = explicit.get(*source).and_then(Option::as_ref) else {
                return false;
            };
            if checker.nodes == 0 || !premises.implied_by(&branch_limits(branch)) {
                return false;
            }
            checker.nodes -= 1;
        }
    }
    true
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
            Case::Reuse { .. } => false,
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

#[cfg(test)]
#[test]
fn reuse_checks_premises_even_when_the_explicit_proof_comes_later() {
    let mut query = super::query::read(
        b"(declare-const x Int)\n(assert (and (<= x 0) (>= x 1)))\n(check-sat)\n",
    )
    .unwrap();
    let source = query.branches[0].clone();
    assert_eq!(source.len(), 2);
    let upper = source
        .iter()
        .position(|row| row.bound == BigInt::ZERO)
        .unwrap();
    let mut stronger = source;
    stronger[upper].bound = (-2).into();
    query.branches.insert(0, stronger);
    let cases = [
        Case::Reuse { source: 1 },
        Case::Cut {
            proof: cuts::Proof {
                steps: vec![[(0, "1".into()), (1, "1".into())]],
                contradiction: 2,
            },
        },
    ];
    assert!(check(&query, &cases));
    query.branches[0][upper].bound = BigInt::one();
    assert!(!check(&query, &cases));
}
