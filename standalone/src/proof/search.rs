use super::query::DivisionRecovery;
use super::{Evidence, Query, Row};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, Zero};
use std::collections::{BTreeMap, VecDeque};

const PAIR_LIMIT: usize = 8192;
const DIVISION_PAIR_LIMIT: usize = 32_768;
const ELIMINATION_LIMIT: &str = "proof search exceeded the linear elimination limit";
const INTEGER_WITNESS: &str =
    "proof search could not find an integer witness or a linear contradiction";
type Weights = BTreeMap<usize, BigInt>;

enum Outcome {
    Contradiction(Weights),
    Witness(BTreeMap<String, BigInt>),
}

enum Order<'a> {
    Declared,
    Sparse,
    Division(DivisionRecovery<'a>),
}

pub fn prove(query: &Query) -> Answer<Evidence> {
    let (budget, initial) = if query.has_dynamic_divisions() {
        (DIVISION_PAIR_LIMIT, Order::Sparse)
    } else {
        (PAIR_LIMIT, Order::Declared)
    };
    let first = match prove_with_order(query, budget, &initial) {
        Err(error) if error == ELIMINATION_LIMIT && matches!(initial, Order::Declared) => {
            prove_with_order(query, budget, &Order::Sparse)
        }
        result => result,
    };
    match first {
        Err(error) if error == INTEGER_WITNESS || error == ELIMINATION_LIMIT => {
            let Some(recovery) = query.division_recovery() else {
                return Err(error);
            };
            prove_with_order(query, budget, &Order::Division(recovery)).or(Err(error))
        }
        result => result,
    }
}

fn prove_with_order(query: &Query, mut budget: usize, order: &Order<'_>) -> Answer<Evidence> {
    let mut contradictions = Vec::new();
    let mut limitation = None;
    for branch in &query.branches {
        match eliminate(branch, query.variables.keys(), &mut budget, order) {
            Ok(Outcome::Contradiction(weights)) => {
                contradictions.push(
                    weights
                        .into_iter()
                        .map(|(index, weight)| (index, weight.to_string()))
                        .collect(),
                );
            }
            Ok(Outcome::Witness(mut model)) => {
                if !query.complete(&mut model)
                    || (matches!(order, Order::Division(_)) && !query.admits(&model))
                {
                    limitation = Some(
                        "linear search did not find a concrete Euclidean division witness".into(),
                    );
                    continue;
                }
                return Ok(Evidence::Sat {
                    witness: model
                        .into_iter()
                        .map(|(symbol, value)| (symbol, value.to_string()))
                        .collect(),
                });
            }
            Err(error) => limitation = Some(error),
        }
    }
    if let Some(error) = limitation {
        return Err(error);
    }
    Ok(Evidence::Unsat { contradictions })
}

fn eliminate<'a>(
    branch: &[Row],
    variables: impl Iterator<Item = &'a String>,
    budget: &mut usize,
    order: &Order<'_>,
) -> Answer<Outcome> {
    let mut rows: BTreeMap<_, _> = branch
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, row)| (row, BTreeMap::from([(index, BigInt::one())])))
        .collect();
    let mut trace = Vec::new();
    let mut remaining = variables.collect::<VecDeque<_>>();
    while let Some(name) = next_variable(&mut remaining, &rows, order) {
        if let Some(proof) = contradiction(&rows) {
            return Ok(Outcome::Contradiction(proof));
        }
        let mut neutral = BTreeMap::new();
        let mut upper = Vec::new();
        let mut lower = Vec::new();
        for (row, weights) in rows {
            let Some(scale) = row.coefficients.get(name) else {
                neutral.insert(row, weights);
                continue;
            };
            if scale.is_positive() {
                upper.push((row, weights));
            } else {
                lower.push((row, weights));
            }
        }
        *budget = budget
            .checked_sub(upper.len() * lower.len())
            .ok_or(ELIMINATION_LIMIT)?;
        for (positive, left_weights) in &upper {
            for (negative, right_weights) in &lower {
                let left = -&negative.coefficients[name];
                let right = &positive.coefficients[name];
                let row = positive.scaled(&left).add(negative, right);
                neutral
                    .entry(row)
                    .or_insert_with(|| combine(left_weights, right_weights, &left, right));
            }
        }
        let constraints = upper
            .into_iter()
            .chain(lower)
            .map(|(row, _)| row)
            .collect::<Vec<_>>();
        trace.push((name, constraints));
        rows = neutral;
    }
    if let Some(proof) = contradiction(&rows) {
        return Ok(Outcome::Contradiction(proof));
    }
    model(trace, order).map(Outcome::Witness)
}

fn next_variable<'a>(
    variables: &mut VecDeque<&'a String>,
    rows: &BTreeMap<Row, Weights>,
    order: &Order<'_>,
) -> Option<&'a String> {
    if matches!(order, Order::Declared) {
        return variables.pop_front();
    }
    let mut counts = BTreeMap::<&str, (usize, usize)>::new();
    for row in rows.keys() {
        for (name, coefficient) in &row.coefficients {
            let entry = counts.entry(name).or_default();
            if coefficient.is_positive() {
                entry.0 += 1;
            } else {
                entry.1 += 1;
            }
        }
    }
    let (index, _) = variables.iter().enumerate().min_by_key(|(_, name)| {
        // Eliminating quotient and remainder variables first leaves their
        // inputs available earlier when constructing a model in reverse.
        let other = matches!(order, Order::Division(recovery) if !recovery.is_result(name));
        (
            other,
            counts
                .get(name.as_str())
                .map_or(0, |(upper, lower)| upper * lower),
        )
    })?;
    variables.remove(index)
}

fn contradiction(rows: &BTreeMap<Row, Weights>) -> Option<Weights> {
    rows.iter().find_map(|(row, weights)| {
        (row.coefficients.is_empty() && row.bound.is_negative()).then(|| weights.clone())
    })
}

fn combine(left: &Weights, right: &Weights, left_scale: &BigInt, right_scale: &BigInt) -> Weights {
    let mut result: Weights = left
        .iter()
        .map(|(&index, weight)| (index, weight * left_scale))
        .collect();
    for (&index, weight) in right {
        *result.entry(index).or_default() += weight * right_scale;
    }
    result
}

fn model(trace: Vec<(&String, Vec<Row>)>, order: &Order<'_>) -> Answer<BTreeMap<String, BigInt>> {
    let mut values = BTreeMap::new();
    for (symbol, rows) in trace.into_iter().rev() {
        if values.contains_key(symbol) {
            continue;
        }
        let mut minimum: Option<BigInt> = None;
        let mut maximum: Option<BigInt> = None;
        for row in rows {
            let coefficient = &row.coefficients[symbol];
            let mut bound = row.bound;
            for (other, coefficient) in &row.coefficients {
                if other != symbol {
                    bound -= coefficient * &values[other];
                }
            }
            if coefficient.is_positive() {
                let top = bound.div_floor(coefficient);
                maximum = Some(if let Some(value) = maximum {
                    value.min(top)
                } else {
                    top
                });
            } else {
                let bottom = bound.div_ceil(coefficient);
                minimum = Some(if let Some(value) = minimum {
                    value.max(bottom)
                } else {
                    bottom
                });
            }
        }
        if minimum
            .as_ref()
            .zip(maximum.as_ref())
            .is_some_and(|(bottom, top)| bottom > top)
        {
            return Err(INTEGER_WITNESS.into());
        }
        let value = minimum
            .filter(BigInt::is_positive)
            .or_else(|| maximum.filter(BigInt::is_negative))
            .unwrap_or_else(BigInt::zero);
        values.insert(symbol.clone(), value);
        if let Order::Division(recovery) = order {
            recovery.fill_ready(&mut values);
        }
    }
    Ok(values)
}
