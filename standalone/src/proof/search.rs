use super::query::{DivisionRecovery, split_ranges};
use super::{Evidence, Query, Row, cuts, splits};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Signed, Zero};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

mod intervals;

const PAIR_LIMIT: usize = 8192;
const DIVISION_PAIR_LIMIT: usize = 32_768;
const SPLIT_PAIR_LIMIT: usize = 262_144;
const SPLIT_INTERVAL_LIMIT: usize = 2_000_000;
const MAX_SPLIT_WIDTH: u32 = 256;
const ELIMINATION_LIMIT: &str = "proof search exceeded the linear elimination limit";
const INTEGER_WITNESS: &str =
    "proof search could not find an integer witness or a linear contradiction";
type Weights = BTreeMap<usize, BigInt>;

enum Outcome<T> {
    Contradiction(T),
    Witness(BTreeMap<String, BigInt>),
}

enum Order<'a> {
    Declared,
    Sparse,
    Division(DivisionRecovery<'a>),
    Integer,
    EqualityPivots,
}

trait Projection {
    type Reference: Clone;

    fn source(&self, index: usize) -> Self::Reference;

    fn normalize(&self, row: Row) -> Row {
        row
    }

    fn add(
        &mut self,
        upper: &Self::Reference,
        lower: &Self::Reference,
        upper_scale: &BigInt,
        lower_scale: &BigInt,
    ) -> Self::Reference;
}

struct Linear;

impl Projection for Linear {
    type Reference = Weights;

    fn source(&self, index: usize) -> Weights {
        BTreeMap::from([(index, BigInt::one())])
    }

    fn add(
        &mut self,
        upper: &Weights,
        lower: &Weights,
        upper_scale: &BigInt,
        lower_scale: &BigInt,
    ) -> Weights {
        let mut result = upper
            .iter()
            .map(|(&index, weight)| (index, weight * upper_scale))
            .collect::<Weights>();
        for (&index, weight) in lower {
            *result.entry(index).or_default() += weight * lower_scale;
        }
        result
    }
}

struct IntegerProjection {
    inputs: usize,
    steps: Vec<cuts::Step>,
}

impl Projection for IntegerProjection {
    type Reference = usize;

    fn source(&self, index: usize) -> usize {
        index
    }

    fn normalize(&self, row: Row) -> Row {
        row.tighten()
    }

    fn add(
        &mut self,
        upper: &usize,
        lower: &usize,
        upper_scale: &BigInt,
        lower_scale: &BigInt,
    ) -> usize {
        let index = self.inputs + self.steps.len();
        self.steps.push([
            (*upper, upper_scale.to_string()),
            (*lower, lower_scale.to_string()),
        ]);
        index
    }
}

impl IntegerProjection {
    fn proof(self, contradiction: usize) -> cuts::Proof {
        let mut pending = vec![contradiction];
        let mut used = BTreeSet::new();
        while let Some(index) = pending.pop() {
            if index >= self.inputs && used.insert(index) {
                pending.extend(
                    self.steps[index - self.inputs]
                        .iter()
                        .map(|(index, _)| *index),
                );
            }
        }
        let renumbered = used
            .iter()
            .enumerate()
            .map(|(index, &original)| (original, self.inputs + index))
            .collect::<BTreeMap<_, _>>();
        let number = |index| renumbered.get(&index).copied().unwrap_or(index);
        let steps = self
            .steps
            .into_iter()
            .enumerate()
            .filter_map(|(offset, step)| {
                used.contains(&(self.inputs + offset))
                    .then(|| step.map(|(index, weight)| (number(index), weight)))
            })
            .collect();
        cuts::Proof {
            steps,
            contradiction: number(contradiction),
        }
    }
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
    let linear = match first {
        Err(error) if error == INTEGER_WITNESS || error == ELIMINATION_LIMIT => {
            if let Some(recovery) = query.division_recovery() {
                prove_with_order(query, budget, &Order::Division(recovery)).or(Err(error))
            } else {
                Err(error)
            }
        }
        result => result,
    };
    linear.or_else(|error| {
        if error == INTEGER_WITNESS || error == ELIMINATION_LIMIT {
            prove_integer(query, budget, &Order::Integer)
                .or_else(|_| prove_integer(query, budget, &Order::EqualityPivots))
                .or_else(|_| prove_split(query, budget))
                .or(Err(error))
        } else {
            Err(error)
        }
    })
}

fn prove_split(query: &Query, branch_budget: usize) -> Answer<Evidence> {
    let mut search = SplitSearch {
        query,
        branch_budget,
        pairs: SPLIT_PAIR_LIMIT,
        intervals: SPLIT_INTERVAL_LIMIT,
        nodes: splits::MAX_NODES,
        steps: cuts::MAX_STEPS,
    };
    let mut contradictions = vec![None; query.branches.len()];
    let mut proven = Vec::<(usize, splits::Premises<'_>)>::new();
    let mut limitation = INTEGER_WITNESS.to_owned();
    for (index, branch) in query.branches.iter().enumerate() {
        if let Some(case) = reuse(branch, &proven) {
            contradictions[index] = Some(case);
            continue;
        }
        let available_steps = search.steps;
        match search.case(&mut branch.clone(), 0) {
            Ok(Outcome::Contradiction(case)) => {
                let premises = splits::Premises::collect(branch, &case).ok_or(INTEGER_WITNESS)?;
                proven.push((index, premises));
                contradictions[index] = Some(case);
            }
            Ok(Outcome::Witness(model)) => return Ok(witness(model)),
            Err(error) => {
                // Work stays charged. A discarded fragment does not
                // take space in the certificate.
                search.steps = available_steps;
                limitation = error;
            }
        }
    }
    for (branch, proof) in query.branches.iter().zip(&mut contradictions) {
        if proof.is_none() {
            *proof = reuse(branch, &proven);
        }
    }
    let contradictions = contradictions
        .into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or(limitation)?;
    if contradictions
        .iter()
        .map(splits::Case::nodes)
        .sum::<usize>()
        > splits::MAX_NODES
    {
        return Err(ELIMINATION_LIMIT.into());
    }
    Ok(Evidence::SplitUnsat { contradictions })
}

fn reuse(branch: &[Row], proven: &[(usize, splits::Premises<'_>)]) -> Option<splits::Case> {
    if proven.is_empty() {
        return None;
    }
    let limits = splits::branch_limits(branch);
    let (source, _) = proven.iter().find(|(_, proof)| proof.implied_by(&limits))?;
    Some(splits::Case::Reuse { source: *source })
}

struct SplitSearch<'a> {
    query: &'a Query,
    branch_budget: usize,
    pairs: usize,
    intervals: usize,
    nodes: usize,
    steps: usize,
}

impl SplitSearch<'_> {
    fn case(&mut self, rows: &mut Vec<Row>, depth: usize) -> Answer<Outcome<splits::Case>> {
        if self.nodes == 0 || depth > splits::MAX_DEPTH {
            return Err(INTEGER_WITNESS.into());
        }
        self.nodes -= 1;
        let mut projection = IntegerProjection {
            inputs: rows.len(),
            steps: Vec::new(),
        };
        let allocation = self.branch_budget.min(self.pairs);
        let mut room = allocation;
        let result = eliminate(
            rows,
            self.query.variables.keys(),
            &mut room,
            &Order::EqualityPivots,
            &mut projection,
        );
        self.pairs -= allocation - room;
        match result {
            Ok(Outcome::Contradiction(index)) => return self.leaf(projection, index),
            Ok(Outcome::Witness(mut model)) => {
                if self.query.complete(&mut model) && self.query.admits(&model) {
                    let encoded = model
                        .iter()
                        .map(|(name, value)| (name.clone(), value.to_string()))
                        .collect();
                    if self.query.text.resolve(&encoded).is_ok() {
                        return Ok(Outcome::Witness(model));
                    }
                }
            }
            Err(_) => {}
        }
        if depth == splits::MAX_DEPTH || self.pairs == 0 {
            return Err(INTEGER_WITNESS.into());
        }
        let Some(ranges) = split_ranges(rows, &mut self.intervals) else {
            projection.steps.clear();
            let allocation = self.branch_budget.min(self.pairs);
            let mut room = allocation;
            let contradiction = intervals::contradiction(rows, &mut projection, &mut room);
            self.pairs -= allocation - room;
            return self.leaf(projection, contradiction.ok_or(INTEGER_WITNESS)?);
        };
        let (variable, midpoint) = self.split(rows, ranges).ok_or(INTEGER_WITNESS)?;
        let [lower, upper] = splits::bounds(&variable, &midpoint);
        rows.push(lower);
        let at_most = self.case(rows, depth + 1);
        rows.pop();
        if let Ok(Outcome::Witness(model)) = at_most {
            return Ok(Outcome::Witness(model));
        }
        rows.push(upper);
        let above = self.case(rows, depth + 1);
        rows.pop();
        match (at_most, above) {
            (Ok(Outcome::Witness(model)), _) | (_, Ok(Outcome::Witness(model))) => {
                Ok(Outcome::Witness(model))
            }
            (Ok(Outcome::Contradiction(at_most)), Ok(Outcome::Contradiction(above))) => {
                Ok(Outcome::Contradiction(splits::Case::Split {
                    variable,
                    midpoint: midpoint.to_string(),
                    at_most: Box::new(at_most),
                    above: Box::new(above),
                }))
            }
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    fn leaf(
        &mut self,
        projection: IntegerProjection,
        contradiction: usize,
    ) -> Answer<Outcome<splits::Case>> {
        let proof = projection.proof(contradiction);
        self.steps = self
            .steps
            .checked_sub(proof.steps.len())
            .ok_or(ELIMINATION_LIMIT)?;
        Ok(Outcome::Contradiction(splits::Case::Cut { proof }))
    }

    fn split(&self, rows: &[Row], ranges: Vec<(&str, BigInt, BigInt)>) -> Option<(String, BigInt)> {
        let mut connected = BTreeMap::<&str, usize>::new();
        for row in rows.iter().filter(|row| row.coefficients.len() > 1) {
            for name in row.coefficients.keys() {
                *connected.entry(name).or_default() += 1;
            }
        }
        ranges
            .into_iter()
            .filter_map(|(name, low, high)| {
                let related = *connected.get(name)?;
                let width = u32::try_from(&high - &low).ok()?;
                (width <= MAX_SPLIT_WIDTH).then(|| {
                    let score = (
                        !self.query.text.byte_symbol(name),
                        width,
                        std::cmp::Reverse(related),
                    );
                    (score, name, (low + high).div_floor(&BigInt::from(2)))
                })
            })
            .min_by_key(|(score, name, _)| (*score, *name))
            .map(|(_, name, midpoint)| (name.to_owned(), midpoint))
    }
}

fn prove_integer(query: &Query, mut budget: usize, order: &Order<'_>) -> Answer<Evidence> {
    let mut contradictions = Vec::with_capacity(query.branches.len());
    let mut limitation = None;
    for branch in &query.branches {
        let mut projection = IntegerProjection {
            inputs: branch.len(),
            steps: Vec::new(),
        };
        match eliminate(
            branch,
            query.variables.keys(),
            &mut budget,
            order,
            &mut projection,
        ) {
            Ok(Outcome::Contradiction(index)) => contradictions.push(projection.proof(index)),
            Ok(Outcome::Witness(mut model)) => {
                if query.complete(&mut model) && query.admits(&model) {
                    return Ok(witness(model));
                }
                limitation = Some(INTEGER_WITNESS.into());
            }
            Err(error) => limitation = Some(error),
        }
    }
    if let Some(error) = limitation {
        return Err(error);
    }
    Ok(Evidence::IntegerUnsat { contradictions })
}

fn prove_with_order(query: &Query, mut budget: usize, order: &Order<'_>) -> Answer<Evidence> {
    let mut contradictions = Vec::new();
    let mut limitation = None;
    for branch in &query.branches {
        match eliminate(
            branch,
            query.variables.keys(),
            &mut budget,
            order,
            &mut Linear,
        ) {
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
                return Ok(witness(model));
            }
            Err(error) => limitation = Some(error),
        }
    }
    if let Some(error) = limitation {
        return Err(error);
    }
    Ok(Evidence::Unsat { contradictions })
}

fn witness(values: BTreeMap<String, BigInt>) -> Evidence {
    Evidence::Sat {
        witness: values
            .into_iter()
            .map(|(symbol, value)| (symbol, value.to_string()))
            .collect(),
    }
}

fn eliminate<'a, P: Projection>(
    branch: &[Row],
    variables: impl Iterator<Item = &'a String>,
    budget: &mut usize,
    order: &Order<'_>,
    projection: &mut P,
) -> Answer<Outcome<P::Reference>> {
    let mut rows: BTreeMap<_, _> = branch
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, row)| (row, projection.source(index)))
        .collect();
    let mut trace = Vec::new();
    let mut remaining = variables.collect::<VecDeque<_>>();
    while !remaining.is_empty() {
        if let Some(proof) = contradiction(&rows) {
            return Ok(Outcome::Contradiction(proof));
        }
        if matches!(order, Order::EqualityPivots)
            && let Some((variable, equality)) = equality_pivot(&remaining, &rows)
        {
            let name = remaining
                .remove(variable)
                .expect("selected equality variable");
            let opposite = equality.scaled(&(-BigInt::one()));
            let positive = rows[&equality].clone();
            let negative = rows[&opposite].clone();
            let mut substituted = BTreeMap::new();
            for (row, reference) in rows {
                let Some(coefficient) = row.coefficients.get(name) else {
                    substituted.entry(row).or_insert(reference);
                    continue;
                };
                if row == equality || row == opposite {
                    continue;
                }
                *budget = budget.checked_sub(1).ok_or(ELIMINATION_LIMIT)?;
                let (pivot, premise) = if coefficient.is_positive() {
                    (&opposite, &negative)
                } else {
                    (&equality, &positive)
                };
                let scale = coefficient.abs();
                let rewritten = projection.normalize(row.add(pivot, &scale));
                if !rewritten.coefficients.is_empty() || rewritten.bound.is_negative() {
                    substituted.entry(rewritten).or_insert_with(|| {
                        projection.add(&reference, premise, &BigInt::one(), &scale)
                    });
                }
            }
            // A unit coefficient determines an integer for every assignment
            // of the remaining variables. Retain its equation for the model.
            trace.push((name, vec![equality, opposite]));
            rows = substituted;
            continue;
        }
        let name = next_variable(&mut remaining, &rows, order).expect("nonempty variable list");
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
                let row = projection.normalize(positive.scaled(&left).add(negative, right));
                neutral
                    .entry(row)
                    .or_insert_with(|| projection.add(left_weights, right_weights, &left, right));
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

fn equality_pivot<T>(
    remaining: &VecDeque<&String>,
    rows: &BTreeMap<Row, T>,
) -> Option<(usize, Row)> {
    let mut occurrences = BTreeMap::<&str, usize>::new();
    for row in rows.keys() {
        for name in row.coefficients.keys() {
            *occurrences.entry(name).or_default() += 1;
        }
    }
    let indexes = remaining
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect::<BTreeMap<_, _>>();
    let minus_one = -BigInt::one();
    rows.keys()
        .filter(|row| {
            row.coefficients.values().any(BigInt::is_one)
                && rows.contains_key(&row.scaled(&minus_one))
        })
        .flat_map(|row| {
            let occurrences = &occurrences;
            let indexes = &indexes;
            row.coefficients
                .iter()
                .filter_map(move |(name, coefficient)| {
                    let index = *indexes.get(name.as_str())?;
                    coefficient.is_one().then(|| {
                        let cost = (row.coefficients.len() - 1) * occurrences[name.as_str()];
                        (cost, index, row)
                    })
                })
        })
        .min_by_key(|(cost, index, _)| (*cost, *index))
        .map(|(_, index, row)| (index, row.clone()))
}

fn next_variable<'a, T>(
    variables: &mut VecDeque<&'a String>,
    rows: &BTreeMap<Row, T>,
    order: &Order<'_>,
) -> Option<&'a String> {
    if matches!(order, Order::Declared) {
        return variables.pop_front();
    }
    let mut counts = BTreeMap::<&str, (usize, usize, bool, bool)>::new();
    let integer = matches!(order, Order::Integer | Order::EqualityPivots);
    let minus_one = -BigInt::one();
    for row in rows.keys() {
        for (name, coefficient) in &row.coefficients {
            let entry = counts.entry(name).or_default();
            if coefficient.is_positive() {
                entry.0 += 1;
                entry.2 |= integer && coefficient.is_one();
            } else {
                entry.1 += 1;
                entry.3 |= integer && coefficient == &minus_one;
            }
        }
    }
    let (index, _) = variables.iter().enumerate().min_by_key(|(_, name)| {
        // Eliminating quotient and remainder variables first leaves their
        // inputs available earlier when constructing a model in reverse.
        let other = matches!(order, Order::Division(recovery) if !recovery.is_result(name));
        let (upper, lower, upper_unit, lower_unit) =
            counts.get(name.as_str()).copied().unwrap_or_default();
        (other, integer && !(upper_unit && lower_unit), upper * lower)
    })?;
    variables.remove(index)
}

fn contradiction<T: Clone>(rows: &BTreeMap<Row, T>) -> Option<T> {
    rows.iter().find_map(|(row, weights)| {
        (row.coefficients.is_empty() && row.bound.is_negative()).then(|| weights.clone())
    })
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
