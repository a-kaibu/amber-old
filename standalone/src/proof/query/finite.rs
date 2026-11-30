use super::{
    Branch, Choices, Expr, Row, Sort, boolean, either, initial_bounds, meet_pruned, reduce, sort,
};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::Signed;
use std::collections::BTreeMap;
use std::rc::Rc;

mod streaming;

const MAX_VALUES: usize = 8;
const MAX_REWRITE_STEPS: usize = 2_000_000;
const MAX_INTERVAL_ROW_VISITS: usize = 2_000_000;

#[derive(Default)]
struct Range {
    lower: Option<BigInt>,
    upper: Option<BigInt>,
    guard_uses: usize,
}

impl Range {
    fn restrict(&mut self, relation: Relation, limit: BigInt) -> bool {
        let mut changed = false;
        if matches!(relation, Relation::Lower | Relation::Equal)
            && self.lower.as_ref().is_none_or(|old| limit > *old)
        {
            self.lower = Some(limit.clone());
            changed = true;
        }
        if matches!(relation, Relation::Upper | Relation::Equal)
            && self.upper.as_ref().is_none_or(|old| limit < *old)
        {
            self.upper = Some(limit);
            changed = true;
        }
        changed
    }

    fn domain(&self) -> Option<(&BigInt, usize)> {
        let low = self.lower.as_ref()?;
        let high = self.upper.as_ref()?;
        let width = usize::try_from(high - low).ok()?;
        (width < MAX_VALUES).then_some((low, width + 1))
    }

    fn empty(&self) -> bool {
        self.lower
            .as_ref()
            .zip(self.upper.as_ref())
            .is_some_and(|(low, high)| low > high)
    }
}

enum Relation {
    Lower,
    Upper,
    Equal,
}

pub(super) fn cases(
    variables: &BTreeMap<String, Sort>,
    assertions: &[Expr<'_>],
) -> Answer<Option<Choices>> {
    expand_cases(variables, assertions, false)
}

pub(super) fn streamed_cases(
    variables: &BTreeMap<String, Sort>,
    assertions: &[Expr<'_>],
) -> Answer<Choices> {
    expand_cases(variables, assertions, true)?.ok_or_else(|| "expected streamed proof paths".into())
}

fn expand_cases(
    variables: &BTreeMap<String, Sort>,
    assertions: &[Expr<'_>],
    streaming: bool,
) -> Answer<Option<Choices>> {
    let mut ranges = BTreeMap::new();
    for assertion in assertions {
        collect_bounds(assertion, variables, &mut ranges);
    }
    if ranges.values().any(Range::empty) {
        return Ok(Some(Vec::new()));
    }
    for assertion in assertions {
        count_guards(assertion, false, &mut ranges);
    }
    let selected = ranges
        .iter()
        .filter(|(_, range)| range.guard_uses > 0)
        .filter_map(|(symbol, range)| {
            let (low, count) = range.domain()?;
            Some((symbol, low, count, range.guard_uses))
        })
        .max_by_key(|(_, _, count, uses)| (*uses, std::cmp::Reverse(*count)));
    let Some((symbol, low, count, _)) = selected else {
        if streaming {
            let mut search = streaming::Paths::new(variables);
            search.visit(assertions, initial_bounds(variables))?;
            return Ok(Some(search.finish()));
        }
        return Ok(None);
    };
    let mut result = Vec::new();
    let mut fuel = MAX_REWRITE_STEPS;
    let mut pruning = MAX_INTERVAL_ROW_VISITS;
    let mut search = streaming.then(|| streaming::Paths::new(variables));
    for offset in 0..count {
        let value = low + offset;
        let magnitude = value.magnitude().to_string();
        let atom = Expr::Atom(&magnitude);
        let literal = if value.is_negative() {
            list("-", [atom])
        } else {
            atom
        };
        let mut specialize = Specialize {
            symbol,
            literal,
            fuel: &mut fuel,
        };
        let formulas = assertions
            .iter()
            .map(|formula| specialize.term(formula))
            .collect::<Answer<Vec<_>>>()?;
        if formulas.iter().any(|term| *term == Expr::Atom("false")) {
            continue;
        }
        let mut bounds = initial_bounds(variables);
        // Carry the case equality into the rows for model reconstruction.
        bounds.extend([
            Row {
                coefficients: BTreeMap::from([((*symbol).to_owned(), BigInt::from(1))]),
                bound: value.clone(),
            },
            Row {
                coefficients: BTreeMap::from([((*symbol).to_owned(), BigInt::from(-1))]),
                bound: -value,
            },
        ]);
        if let Some(search) = &mut search {
            search.visit(&formulas, bounds)?;
            continue;
        }
        let mut expand = Expand {
            variables,
            fuel: &mut pruning,
        };
        let mut branches = vec![bounds];
        for assertion in &formulas {
            if branches.is_empty() {
                break;
            }
            branches = expand.term(assertion, &branches, true)?;
        }
        result = either::<true>(result, branches)?;
    }
    Ok(Some(search.map_or(result, streaming::Paths::finish)))
}

struct Expand<'a> {
    variables: &'a BTreeMap<String, Sort>,
    fuel: &'a mut usize,
}

impl Expand<'_> {
    fn term(&mut self, term: &Expr<'_>, starting: &[Branch], positive: bool) -> Answer<Choices> {
        if starting.is_empty() {
            return Ok(Vec::new());
        }
        match term.prefix() {
            Ok((operator @ ("and" | "or"), terms)) => {
                if (operator == "and") == positive {
                    let mut result = starting.to_vec();
                    for term in terms {
                        result = self.term(term, &result, positive)?;
                    }
                    Ok(result)
                } else {
                    let mut result = Vec::new();
                    for term in terms {
                        result = either::<true>(result, self.term(term, starting, positive)?)?;
                    }
                    Ok(result)
                }
            }
            Ok(("not", [operand])) => self.term(operand, starting, !positive),
            Ok(("=>", [left, right])) => {
                let premise = self.term(left, starting, !positive)?;
                if positive {
                    either::<true>(premise, self.term(right, starting, true)?)
                } else {
                    self.term(right, &premise, false)
                }
            }
            Ok(("ite", [condition, yes, no])) => {
                self.conditional(condition, (yes, positive), (no, positive), starting)
            }
            Ok((operator @ ("=" | "distinct"), [left, right]))
                if sort(left, self.variables)? == Sort::Bool
                    && sort(right, self.variables)? == Sort::Bool =>
            {
                let equal = (operator == "=") == positive;
                self.conditional(left, (right, equal), (right, !equal), starting)
            }
            _ => {
                let alternatives = boolean::<true>(term, self.variables, positive)?;
                if alternatives.as_slice() == [Vec::new()] {
                    return Ok(starting.to_vec());
                }
                meet_pruned::<true>(starting, &alternatives, |rows| feasible(rows, self.fuel))
            }
        }
    }

    fn conditional(
        &mut self,
        condition: &Expr<'_>,
        yes: (&Expr<'_>, bool),
        no: (&Expr<'_>, bool),
        starting: &[Branch],
    ) -> Answer<Choices> {
        let holds = self.term(condition, starting, true)?;
        let missing = self.term(condition, starting, false)?;
        let yes = self.term(yes.0, &holds, yes.1)?;
        let no = self.term(no.0, &missing, no.1)?;
        either::<true>(yes, no)
    }
}

fn feasible(rows: &BTreeMap<BTreeMap<String, BigInt>, BigInt>, fuel: &mut usize) -> bool {
    intervals(rows.iter(), rows.len(), fuel).is_some()
}

pub(in crate::proof) fn split_ranges<'a>(
    rows: &'a [Row],
    fuel: &mut usize,
) -> Option<Vec<(&'a str, BigInt, BigInt)>> {
    Some(
        intervals(
            rows.iter().map(|row| (&row.coefficients, &row.bound)),
            rows.len(),
            fuel,
        )?
        .into_iter()
        .filter_map(|(name, range)| {
            let (low, high) = range.lower.zip(range.upper)?;
            (low < high).then_some((name, low, high))
        })
        .collect(),
    )
}

fn intervals<'a>(
    rows: impl Iterator<Item = (&'a BTreeMap<String, BigInt>, &'a BigInt)> + Clone,
    row_count: usize,
    fuel: &mut usize,
) -> Option<BTreeMap<&'a str, Range>> {
    // This check only discards a branch when its integer intervals contradict
    // a row. The original rows remain available for certificate checking.
    let mut known = BTreeMap::<&str, Range>::new();
    for _ in 0..8 {
        let Some(next) = fuel.checked_sub(row_count) else {
            break;
        };
        *fuel = next;
        let mut changed = false;
        for (coefficients, bound) in rows.clone() {
            let mut sum = BigInt::ZERO;
            let mut missing = 0;
            let terms = coefficients
                .iter()
                .map(|(name, factor)| {
                    let contribution = known.get(name.as_str()).and_then(|range| {
                        let edge = if factor.is_positive() {
                            &range.lower
                        } else {
                            &range.upper
                        };
                        edge.as_ref().map(|edge| factor * edge)
                    });
                    if let Some(value) = &contribution {
                        sum += value;
                    } else {
                        missing += 1;
                    }
                    (name.as_str(), factor, contribution)
                })
                .collect::<Vec<_>>();
            if missing == 0 && sum > *bound {
                return None;
            }
            for (name, factor, contribution) in terms {
                // Isolate this variable using the minimum contribution of
                // every other term in the inequality.
                if missing > usize::from(contribution.is_none()) {
                    continue;
                }
                let available = bound - &sum + contribution.unwrap_or_default();
                let (relation, limit) = if factor.is_positive() {
                    (Relation::Upper, available.div_floor(factor))
                } else {
                    (Relation::Lower, available.div_ceil(factor))
                };
                let range = known.entry(name).or_default();
                changed |= range.restrict(relation, limit);
                if range.empty() {
                    return None;
                }
            }
        }
        if !changed {
            break;
        }
    }
    Some(known)
}

fn collect_bounds<'a>(
    assertion: &Expr<'a>,
    variables: &BTreeMap<String, Sort>,
    ranges: &mut BTreeMap<&'a str, Range>,
) {
    // Only unconditional conjuncts can bound all models of the query.
    if let Ok(("and", conjuncts)) = assertion.prefix() {
        for term in conjuncts {
            collect_bounds(term, variables, ranges);
        }
    } else if let Some((symbol, relation, limit)) = bound(assertion)
        && variables.get(symbol) == Some(&Sort::Int)
    {
        ranges.entry(symbol).or_default().restrict(relation, limit);
    }
}

fn count_guards(root: &Expr<'_>, condition: bool, ranges: &mut BTreeMap<&str, Range>) {
    if condition
        && let Some((symbol, _, _)) = bound(root)
        && let Some(range) = ranges.get_mut(symbol)
    {
        range.guard_uses += 1;
    }
    if let Ok((operator, operands)) = root.prefix() {
        for (index, operand) in operands.iter().enumerate() {
            count_guards(
                operand,
                condition || (operator == "ite" && index == 0),
                ranges,
            );
        }
    }
}

fn bound<'a>(term: &Expr<'a>) -> Option<(&'a str, Relation, BigInt)> {
    let (operator, [left, right]) = term.prefix().ok()? else {
        return None;
    };
    let (symbol, limit, reversed) = if let Expr::Atom(name) = left
        && let Some(number) = literal_integer(right)
    {
        (*name, number, false)
    } else if let Expr::Atom(name) = right {
        (*name, literal_integer(left)?, true)
    } else {
        return None;
    };
    let (relation, adjustment) = match (operator, reversed) {
        ("=", _) => (Relation::Equal, 0),
        ("<=", false) | (">=", true) => (Relation::Upper, 0),
        ("<=", true) | (">=", false) => (Relation::Lower, 0),
        ("<", false) | (">", true) => (Relation::Upper, -1),
        ("<", true) | (">", false) => (Relation::Lower, 1),
        _ => return None,
    };
    Some((symbol, relation, limit + adjustment))
}

fn literal_integer(term: &Expr<'_>) -> Option<BigInt> {
    match term {
        Expr::Atom(number) => number.parse().ok(),
        _ => match term.prefix().ok()? {
            ("-", [Expr::Atom(number)]) => Some(-number.parse::<BigInt>().ok()?),
            _ => None,
        },
    }
}

struct Specialize<'a, 'fuel> {
    symbol: &'a str,
    literal: Expr<'a>,
    fuel: &'fuel mut usize,
}

impl<'a> Specialize<'a, '_> {
    fn term(&mut self, term: &Expr<'a>) -> Answer<Expr<'a>> {
        *self.fuel = self
            .fuel
            .checked_sub(1)
            .ok_or("finite proof specialization exceeded its term budget")?;
        if let Expr::Atom(name) = term {
            return Ok(if *name == self.symbol {
                self.literal.clone()
            } else {
                term.clone()
            });
        }
        let (operator, operands) = term.prefix()?;
        match (operator, operands) {
            // Bound names and their sorts belong to the quantifier.
            ("exists" | "forall", _) => Ok(term.clone()),
            ("ite", [condition, yes, no]) => {
                let condition = self.term(condition)?;
                match condition {
                    Expr::Atom("true") => self.term(yes),
                    Expr::Atom("false") => self.term(no),
                    _ => {
                        let yes = self.term(yes)?;
                        let no = self.term(no)?;
                        Ok(if yes == no {
                            yes
                        } else {
                            list(operator, [condition, yes, no])
                        })
                    }
                }
            }
            ("and" | "or", _) => {
                let (neutral, absorbs) = if operator == "and" {
                    ("true", "false")
                } else {
                    ("false", "true")
                };
                let mut children = Vec::new();
                for operand in operands {
                    match self.term(operand)? {
                        Expr::Atom(name) if name == absorbs => return Ok(Expr::Atom(absorbs)),
                        Expr::Atom(name) if name == neutral => {}
                        value => children.push(value),
                    }
                }
                Ok(match children.as_slice() {
                    [] => Expr::Atom(neutral),
                    [single] => single.clone(),
                    _ => list(operator, children),
                })
            }
            ("not", [operand]) => Ok(match self.term(operand)? {
                Expr::Atom("true") => Expr::Atom("false"),
                Expr::Atom("false") => Expr::Atom("true"),
                value => list(operator, [value]),
            }),
            _ => {
                let children = operands
                    .iter()
                    .map(|child| self.term(child))
                    .collect::<Answer<Vec<_>>>()?;
                if let [left, right] = children.as_slice()
                    && let Some(known) = evaluate(operator, left, right)
                {
                    return Ok(Expr::Atom(if known { "true" } else { "false" }));
                }
                Ok(list(operator, children))
            }
        }
    }
}

fn evaluate(operator: &str, left: &Expr<'_>, right: &Expr<'_>) -> Option<bool> {
    if operator == "=>" {
        return match (left, right) {
            (Expr::Atom("false"), _) | (_, Expr::Atom("true")) => Some(true),
            (Expr::Atom("true"), Expr::Atom("false")) => Some(false),
            _ => None,
        };
    }
    if !matches!(operator, "=" | "distinct" | "<" | "<=" | ">" | ">=") {
        return None;
    }
    let left = reduce::constant_integer(left)?;
    let right = reduce::constant_integer(right)?;
    Some(match operator {
        "=" => left == right,
        "distinct" => left != right,
        "<" => left < right,
        "<=" => left <= right,
        ">" => left > right,
        _ => left >= right,
    })
}

fn list<'a>(operator: &'a str, children: impl IntoIterator<Item = Expr<'a>>) -> Expr<'a> {
    Expr::List(Rc::new(
        std::iter::once(Expr::Atom(operator))
            .chain(children)
            .collect(),
    ))
}

#[cfg(test)]
#[test]
fn interval_pruning_rounds_both_bounds_over_integers() {
    let x = String::from("x");
    let y = String::from("y");
    let mut rows = BTreeMap::from([
        (BTreeMap::from([(x.clone(), (-2).into())]), (-3).into()),
        (
            BTreeMap::from([(x.clone(), 2.into()), (y.clone(), 1.into())]),
            0.into(),
        ),
        (
            BTreeMap::from([(x, (-2).into()), (y.clone(), (-1).into())]),
            0.into(),
        ),
        (BTreeMap::from([(y.clone(), (-1).into())]), 3.into()),
    ]);
    assert!(!feasible(&rows, &mut 64));
    rows.insert(BTreeMap::from([(y, (-1).into())]), 4.into());
    assert!(feasible(&rows, &mut 64));
}
