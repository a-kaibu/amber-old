use crate::{
    common::*,
    machine::{Byte, Claim, Diagnostic, Obligation, Status, Word},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "rule")]
pub enum Rule {
    AffineZero {
        difference: [u64; 3],
    },
    SameByte {
        atom: Byte,
    },
    CheckedDispatch {
        blocks: usize,
    },
    VerifiedCallee {
        role: Role,
    },
    CheckedTransition {
        lemma: crate::stream_proof::Lemma,
        case: u16,
    },
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub obligation: String,
    pub entry: Role,
    pub offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub length: Option<usize>,
    pub rule: Rule,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "input")]
pub enum Input {
    Add {
        a: u64,
        b: u64,
    },
    Copy {
        len: usize,
        source: Vec<u8>,
        prior_output: Vec<u8>,
    },
    Up {
        len: usize,
        filtered: Vec<u8>,
        previous: Vec<u8>,
        prior_output: Vec<u8>,
        commit: bool,
    },
    ProcessEntry,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "decision")]
pub enum Decision {
    Evidence { steps: Vec<Step> },
    Counterexample { obligation: String, input: Input },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ProverResponse {
    #[serde(flatten)]
    pub decision: Decision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generator: Option<crate::metrics::Sample>,
}

pub fn produce(obligations: &[Obligation]) -> Answer<Decision> {
    let mut steps = Vec::new();
    for obligation in obligations {
        let rule = match obligation.claim {
            Claim::Word { actual, expected } => {
                let difference = actual.combine(expected, true, u64::MAX).0;
                if difference != [0; 3] {
                    let input = if obligation.entry == Role::Start {
                        Input::ProcessEntry
                    } else {
                        let (a, b) = [(0, 0), (1, 0), (0, 1)]
                            .into_iter()
                            .find(|(a, b)| actual.evaluate(*a, *b) != expected.evaluate(*a, *b))
                            .ok_or("invalid affine counterexample")?;
                        Input::Add { a, b }
                    };
                    return Ok(Decision::Counterexample {
                        obligation: obligation.id.clone(),
                        input,
                    });
                }
                Rule::AffineZero { difference }
            }
            Claim::Byte { actual, expected } => {
                if actual != expected {
                    let mut inputs: [Vec<u8>; 3] = std::array::from_fn(|_| vec![0; CAP]);
                    // For affine bytes, zero and the basis vectors distinguish any two terms.
                    for point in 0..=3 * CAP {
                        if point > 0 {
                            let i = point - 1;
                            inputs[i / CAP][i % CAP] = 1;
                        }
                        let [source, previous, prior_output] = &inputs;
                        let different = actual.eval(source, previous, prior_output)
                            != expected.eval(source, previous, prior_output);
                        if different {
                            let len = obligation.length.ok_or("buffer length missing")?;
                            let [source, previous, prior_output] = inputs;
                            let input = match obligation.entry {
                                Role::Copy => Input::Copy {
                                    len,
                                    source,
                                    prior_output,
                                },
                                Role::UpSpan | Role::UpCommit => Input::Up {
                                    len,
                                    filtered: source,
                                    previous,
                                    prior_output,
                                    commit: obligation.entry == Role::UpCommit,
                                },
                                _ => return Err("unexpected byte contract".into()),
                            };
                            return Ok(Decision::Counterexample {
                                obligation: obligation.id.clone(),
                                input,
                            });
                        }
                        if point > 0 {
                            let i = point - 1;
                            inputs[i / CAP][i % CAP] = 0;
                        }
                    }
                    return Err("could not construct byte counterexample".into());
                }
                Rule::SameByte { atom: actual }
            }
            Claim::Callee { role } => Rule::VerifiedCallee { role },
            Claim::VectorDispatch { blocks } => Rule::CheckedDispatch { blocks },
            Claim::Transition { lemma, case } => Rule::CheckedTransition { lemma, case },
        };
        steps.push(Step {
            obligation: obligation.id.clone(),
            entry: obligation.entry,
            offset: obligation.offset,
            length: obligation.length,
            rule,
        });
    }
    Ok(Decision::Evidence { steps })
}

pub fn check(obligations: &[Obligation], steps: &[Step]) -> Answer<()> {
    require(
        obligations.len() == steps.len(),
        "proof step count differs from regenerated obligations",
    )?;
    for (obligation, step) in obligations.iter().zip(steps) {
        let matches = match (obligation.claim, &step.rule) {
            (
                Claim::Word {
                    actual: Word(a),
                    expected: Word(b),
                },
                Rule::AffineZero { difference },
            ) => {
                *difference == [0; 3]
                    && a.iter()
                        .zip(b)
                        .zip(difference)
                        .all(|((a, b), d)| b.wrapping_add(*d) == *a)
            }
            (Claim::Byte { actual, expected }, Rule::SameByte { atom }) => {
                actual == *atom && expected == *atom
            }
            (Claim::Callee { role }, Rule::VerifiedCallee { role: checked }) => role == *checked,
            (Claim::Transition { lemma, case }, Rule::CheckedTransition { lemma: l, case: c }) => {
                lemma == *l && case == *c
            }
            (Claim::VectorDispatch { blocks }, Rule::CheckedDispatch { blocks: checked }) => {
                blocks == *checked
            }
            _ => false,
        };
        require(
            step.obligation == obligation.id
                && step.entry == obligation.entry
                && step.offset == obligation.offset
                && step.length == obligation.length
                && matches,
            format!("invalid proof step for {}", obligation.id),
        )?;
    }
    Ok(())
}

pub fn counterexample(obligations: &[Obligation], id: &str, input: &Input) -> Answer<Diagnostic> {
    let condition = obligations
        .iter()
        .find(|item| item.id == id)
        .ok_or("unknown counterexample obligation")?;
    let values = match (condition.entry, condition.claim, input) {
        (Role::Add, Claim::Word { actual, expected }, Input::Add { a, b }) => {
            (actual.evaluate(*a, *b), expected.evaluate(*a, *b))
        }
        (Role::Start, Claim::Word { actual, expected }, Input::ProcessEntry) => (
            actual.constant().ok_or("symbolic process result")?,
            expected.constant().ok_or("symbolic process contract")?,
        ),
        (
            Role::Copy,
            Claim::Byte { actual, expected },
            Input::Copy {
                len,
                source,
                prior_output,
            },
        ) if Some(*len) == condition.length => {
            byte_values(actual, expected, source, &[], prior_output)?
        }
        (
            role @ (Role::UpSpan | Role::UpCommit),
            Claim::Byte { actual, expected },
            Input::Up {
                len,
                filtered,
                previous,
                prior_output,
                commit,
            },
        ) if Some(*len) == condition.length && *commit == (role == Role::UpCommit) => {
            byte_values(actual, expected, filtered, previous, prior_output)?
        }
        _ => return Err("counterexample input has the wrong shape".into()),
    };
    require(
        values.0 != values.1,
        "claimed counterexample does not violate the obligation",
    )?;
    Ok(Diagnostic {
        status: Status::Refuted,
        obligation: id.to_owned(),
        entry: Some(condition.entry),
        offset: Some(condition.offset),
        length: condition.length,
        message: format!("observed {}, required {}", values.0, values.1),
    })
}

fn byte_values(
    actual: Byte,
    expected: Byte,
    source: &[u8],
    previous: &[u8],
    output: &[u8],
) -> Answer<(u64, u64)> {
    let evaluate = |term: Byte| {
        term.eval(source, previous, output)
            .map(u64::from)
            .ok_or_else(|| "counterexample input has a missing byte".to_string())
    };
    Ok((evaluate(actual)?, evaluate(expected)?))
}
