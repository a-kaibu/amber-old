use crate::{
    common::*,
    machine::{Byte, Claim, Diagnostic, Obligation, Status, Word},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "rule")]
pub enum Rule {
    AffineZero { difference: [u64; 3] },
    SameByte { atom: Byte },
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub obligation: String,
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
        source: [u8; CAP],
        prior_output: [u8; CAP],
    },
    ProcessEntry,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "decision")]
pub enum Decision {
    Evidence { steps: Vec<Step> },
    Counterexample { obligation: String, input: Input },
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
                    for (source, prior_output) in [([0; CAP], [0; CAP]), ([1; CAP], [2; CAP])]
                        .into_iter()
                        .chain((0..CAP).flat_map(|i| {
                            let mut mark = [0; CAP];
                            mark[i] = 1;
                            [(mark, [0; CAP]), ([0; CAP], mark)]
                        }))
                    {
                        if actual.eval(&source, &prior_output)
                            != expected.eval(&source, &prior_output)
                        {
                            let input = Input::Copy {
                                len: obligation.length.ok_or("copy length missing")?,
                                source,
                                prior_output,
                            };
                            return Ok(Decision::Counterexample {
                                obligation: obligation.id.clone(),
                                input,
                            });
                        }
                    }
                    return Err("could not construct byte counterexample".into());
                }
                Rule::SameByte { atom: actual }
            }
        };
        steps.push(Step {
            obligation: obligation.id.clone(),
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
            _ => false,
        };
        require(
            step.obligation == obligation.id && matches,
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
        ) if Some(*len) == condition.length => (
            u64::from(actual.eval(source, prior_output).ok_or("bad source atom")?),
            u64::from(
                expected
                    .eval(source, prior_output)
                    .ok_or("bad expected atom")?,
            ),
        ),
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
