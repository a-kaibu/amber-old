use crate::ir::Answer;
use num_bigint::BigInt;
use num_integer::Integer;
use num_traits::{One, Zero};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

mod division;
pub(super) use division::DivisionRecovery;
mod finite;
pub(super) use finite::split_ranges;
mod polynomial;
mod quantifier;
mod reduce;
mod shared;
pub(super) mod text;

const BRANCH_LIMIT: usize = 128;
const ROW_LIMIT: usize = 1024;
const ROW_LIMIT_ERROR: &str = "too many proof inequalities";
const VARIABLE_LIMIT: usize = 1024;
// A reconstructed vector can place a chain of pairs between two sequences of projections.
const PARSE_DEPTH_LIMIT: usize = 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Row {
    pub coefficients: BTreeMap<String, BigInt>,
    pub bound: BigInt,
}

impl Row {
    pub fn scaled(&self, weight: &BigInt) -> Self {
        Self {
            coefficients: self
                .coefficients
                .iter()
                .map(|(name, value)| (name.clone(), value * weight))
                .collect(),
            bound: &self.bound * weight,
        }
    }

    pub fn add(&self, other: &Self, weight: &BigInt) -> Self {
        let mut result = self.clone();
        result.bound += &other.bound * weight;
        for (name, coefficient) in &other.coefficients {
            *result.coefficients.entry(name.clone()).or_default() += coefficient * weight;
        }
        result.coefficients.retain(|_, value| !value.is_zero());
        result
    }

    pub(super) fn tighten(mut self) -> Self {
        let divisor = self
            .coefficients
            .values()
            .fold(BigInt::zero(), |factor, coefficient| {
                factor.gcd(coefficient)
            });
        if divisor > BigInt::one() {
            self.bound = self.bound.div_floor(&divisor);
            for coefficient in self.coefficients.values_mut() {
                *coefficient /= &divisor;
            }
        }
        self
    }

    fn evaluate(&self, witness: &BTreeMap<String, BigInt>) -> Option<BigInt> {
        self.coefficients
            .iter()
            .try_fold(BigInt::zero(), |sum, (name, factor)| {
                Some(sum + witness.get(name)? * factor)
            })
    }
}

type Branch = Vec<Row>;
type Choices = Vec<Branch>;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Sort {
    Int,
    Bool,
}

pub struct Query {
    pub variables: BTreeMap<String, Sort>,
    pub branches: Choices,
    pub(super) independent_measured_results: bool,
    pub(super) text: text::Model,
    structured: reduce::Model,
    fixed_divisions: Vec<division::FixedCell>,
    divisions: Vec<division::Cell>,
}

impl Query {
    pub(super) fn has_dynamic_divisions(&self) -> bool {
        !self.divisions.is_empty()
    }

    pub(super) fn admits(&self, witness: &BTreeMap<String, BigInt>) -> bool {
        self.divisions.iter().all(|cell| cell.admits(witness))
            && self.branches.iter().any(|branch| {
                branch.iter().all(|row| {
                    let value = row
                        .coefficients
                        .iter()
                        .map(|(name, factor)| &witness[name] * factor)
                        .sum::<BigInt>();
                    value <= row.bound
                })
            })
    }

    pub(super) fn complete(&self, witness: &mut BTreeMap<String, BigInt>) -> bool {
        self.divisions.is_empty()
            || (self.divisions.iter().all(|cell| cell.complete(witness)) && self.admits(witness))
    }

    pub(super) fn division_recovery(&self) -> Option<DivisionRecovery<'_>> {
        DivisionRecovery::new(&self.fixed_divisions, &self.variables)
    }

    pub(super) fn model_value(
        &self,
        name: &str,
        witness: &BTreeMap<String, String>,
        text: &text::Values<'_>,
    ) -> Answer<String> {
        if let Some(value) = self.structured.value(name, witness, text) {
            return value;
        }
        let value = witness
            .get(name)
            .ok_or_else(|| format!("unknown requested model value {name}"))?;
        if let Some(token) = text.value(name, value) {
            return Ok(token);
        }
        model_scalar(value, self.variables[name])
    }
}

fn model_scalar(value: &str, sort: Sort) -> Answer<String> {
    match (sort, value) {
        (Sort::Bool, "0") => Ok("false".into()),
        (Sort::Bool, "1") => Ok("true".into()),
        (Sort::Bool, _) => Err("invalid Boolean in proof model".into()),
        (Sort::Int, value) => {
            if let Some(magnitude) = value.strip_prefix('-') {
                return Ok(format!("(- {magnitude})"));
            }
            Ok(value.to_owned())
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Expr<'a> {
    Atom(&'a str),
    List(Rc<Vec<Expr<'a>>>),
}

impl<'a> Expr<'a> {
    fn name(&self) -> Answer<&'a str> {
        match self {
            Self::Atom(name) => Ok(name),
            _ => Err("expected an SMT atom".into()),
        }
    }

    pub(super) fn prefix(&self) -> Answer<(&'a str, &[Expr<'a>])> {
        match self {
            Self::List(items) => {
                let (head, tail) = items.split_first().ok_or("expected a nonempty SMT list")?;
                Ok((head.name()?, tail))
            }
            _ => Err("expected an SMT application".into()),
        }
    }

    pub(super) fn instantiate(&self, values: &BTreeMap<String, String>) -> String {
        match self {
            Self::Atom(name) => values
                .get(*name)
                .cloned()
                .unwrap_or_else(|| (*name).to_owned()),
            Self::List(items) => {
                let terms = items
                    .iter()
                    .map(|term| term.instantiate(values))
                    .collect::<Vec<_>>();
                format!("({})", terms.join(" "))
            }
        }
    }
}

pub(super) fn parse_term(text: &str) -> Answer<Expr<'_>> {
    let mut tokens = Tokens { remainder: text }.peekable();
    let term = parse_expression(&mut tokens, &mut None)?;
    if tokens.peek().is_some() {
        return Err("unexpected tokens after proof term".into());
    }
    Ok(term)
}

pub(super) fn requested_values(request: &str) -> Answer<Vec<&str>> {
    let term = parse_term(request)?;
    let ("get-value", [Expr::List(symbols)]) = term.prefix()? else {
        return Err("invalid get-value request".into());
    };
    symbols.iter().map(Expr::name).collect()
}

pub(super) fn previous_text_encoding(input: &[u8]) -> Option<Vec<u8>> {
    let source = std::str::from_utf8(input).ok()?;
    let mut tokens = Tokens { remainder: source };
    let mut encoded = Vec::new();
    let mut previous_end = 0;
    while let Some(token) = tokens.next() {
        if matches!(token, "str.++" | "str.len" | "str.to_code" | "str.substr") {
            // The earlier spelling did not preserve concatenation or length.
            return None;
        }
        if text::is_literal(token) && !token.starts_with("\"@") {
            let end = source.len() - tokens.remainder.len();
            encoded.extend_from_slice(&input[previous_end..end - token.len()]);
            encoded.extend_from_slice(text::encode_legacy(&text::decode(token)?).as_bytes());
            previous_end = end;
        }
    }
    if previous_end == 0 {
        return None;
    }
    encoded.extend_from_slice(&input[previous_end..]);
    Some(encoded)
}

pub fn read(input: &[u8]) -> Answer<Query> {
    read_with_values(input, &[])
}

pub(super) fn read_with_values(input: &[u8], names: &[&str]) -> Answer<Query> {
    normalize(input, names, true).or_else(|error| {
        if error != ROW_LIMIT_ERROR {
            return Err(error);
        }
        // Existing certificates refer to the original branch and row indices.
        // Use a separate Boolean domain budget only when that path fails.
        normalize(input, names, false).or(Err(error))
    })
}

fn normalize(input: &[u8], names: &[&str], inline_boolean_bounds: bool) -> Answer<Query> {
    let read = |reduced| read_reduced_with_finite_cases(reduced, false, inline_boolean_bounds);
    let read_with_cases =
        |reduced| read_reduced_with_finite_cases(reduced, true, inline_boolean_bounds);
    read_linear::<false>(input, inline_boolean_bounds)
        .or_else(|_| {
            let reduced = reduce::lower(input, names, reduce::Mode::Plain)?;
            let has_byte_reads = reduced.text.has_reads();
            read(reduced).or_else(|original| {
                if !has_byte_reads {
                    return Err(original);
                }
                // Keep the original rows for existing certificates. If their
                // expansion fails, share each byte's range check across its uses.
                read(reduce::lower(input, names, reduce::Mode::AliasByteReads)?).or(Err(original))
            })
        })
        .or_else(|original| {
            if !normalization_limit(&original) {
                return Err(original);
            }
            // Preserve the normalized rows used by existing certificates.
            // Try bounds only when the original normalization hits a limit.
            reduce::lower(input, names, reduce::Mode::Bounds)
                .and_then(read)
                .or_else(|error| {
                    if !normalization_limit(&error) {
                        return Err(original);
                    }
                    reduce::lower(input, names, reduce::Mode::AffineTables)
                        .and_then(read)
                        .or(Err(original))
                })
        })
        .or_else(|original| {
            if !normalization_limit(&original) && !unresolved_text(&original) {
                return Err(original);
            }
            if !input.windows(4).any(|word| word == b"str.") {
                return Err(original);
            }
            reduce::lower(input, names, reduce::Mode::BoundedText)
                .and_then(read)
                .or(Err(original))
        })
        .or_else(|original| {
            if !normalization_limit(&original)
                && !matches!(
                    original.as_str(),
                    "normalized SMT term exceeds its size limit"
                        | "normalized proof exceeds its size limit"
                )
            {
                return Err(original);
            }
            reduce::lower(input, names, reduce::Mode::SharedTerms)
                .and_then(read_with_cases)
                .or_else(|_| {
                    reduce::lower(input, names, reduce::Mode::FusedTables).and_then(read_with_cases)
                })
                .or(Err(original))
        })
        .or_else(|original| {
            if !input.windows(16).any(|word| word == b"(amber_measured_") {
                return Err(original);
            }
            reduce::lower(input, names, reduce::Mode::MeasuredRelations)
                .and_then(read_with_cases)
                .map(|mut query| {
                    query.independent_measured_results = true;
                    query
                })
                .or(Err(original))
        })
        .or_else(|original| {
            if !unresolved_text(&original) {
                return Err(original);
            }
            // Preserve existing proof rows when their normalization succeeds.
            reduce::lower(input, names, reduce::Mode::Discriminants)
                .and_then(read_with_cases)
                .or(Err(original))
        })
        .or_else(|original| {
            if !(branch_expansion_limit(&original) || unresolved_text(&original))
                || !input.windows(7).any(|word| word == b"str.len")
            {
                return Err(original);
            }
            reduce::lower(input, names, reduce::Mode::LengthBounds)
                .and_then(read_with_cases)
                .or(Err(original))
        })
}

fn normalization_limit(error: &str) -> bool {
    branch_expansion_limit(error)
        || matches!(
            error,
            reduce::TERM_BUDGET | "symbolic byte lookup in a literal exceeds the proof limit"
        )
}

fn unresolved_text(error: &str) -> bool {
    matches!(
        error,
        "unsupported integer proof operator amber_slice"
            | "unsupported integer proof operator amber_word"
    )
}

fn branch_expansion_limit(error: &str) -> bool {
    matches!(
        error,
        "too many Boolean proof branches" | "too many piecewise integer terms"
    )
}

fn read_reduced_with_finite_cases(
    reduced: reduce::Lowered,
    try_finite_cases: bool,
    inline_boolean_bounds: bool,
) -> Answer<Query> {
    let compact = || read_linear::<true>(&reduced.bytes, inline_boolean_bounds);
    let linear = if reduced.compact {
        compact()
    } else {
        read_linear::<false>(&reduced.bytes, inline_boolean_bounds).or_else(|_| compact())
    };
    let mut query = linear.or_else(|error| {
        if try_finite_cases && branch_expansion_limit(&error) {
            let (variables, assertions) = parse_linear(&reduced.bytes)?;
            let branches = match finite::cases(&variables, &assertions) {
                Ok(Some(branches)) => branches,
                Ok(None) => finite::streamed_cases(&variables, &assertions)?,
                Err(error) if branch_expansion_limit(&error) => {
                    finite::streamed_cases(&variables, &assertions)?
                }
                Err(error) => return Err(error),
            };
            return Ok(linear_query(variables, branches));
        }
        Err(error)
    })?;
    query.text = reduced.text;
    query.structured = reduced.structured;
    query.branches = division::specialize(query.branches, &reduced.divisions);
    query.fixed_divisions = reduced.fixed_divisions;
    query.divisions = reduced.divisions;
    Ok(query)
}

fn read_linear<const COMPACT: bool>(input: &[u8], inline_boolean_bounds: bool) -> Answer<Query> {
    let (variables, assertions) = parse_linear(input)?;
    let branches = if inline_boolean_bounds {
        expand_assertions::<COMPACT>(&variables, &assertions, initial_bounds(&variables))?
    } else {
        let branches = expand_assertions::<COMPACT>(&variables, &assertions, Vec::new())?;
        attach_boolean_bounds::<COMPACT>(branches, &variables)
    };
    Ok(linear_query(variables, branches))
}

fn parse_linear(input: &[u8]) -> Answer<(BTreeMap<String, Sort>, Vec<Expr<'_>>)> {
    let text = std::str::from_utf8(input).map_err(|_| "SMT input is not UTF-8")?;
    let tokens = Tokens { remainder: text };
    let mut variables = BTreeMap::new();
    let mut assertions = Vec::new();
    let mut checked = false;
    let mut parser = tokens.peekable();
    while parser.peek().is_some() {
        if checked {
            return Err("extra command after SMT check-sat".into());
        }
        let form = parse_expression(&mut parser, &mut None)?;
        match form.prefix()? {
            ("set-option", [_, _]) | ("declare-datatypes", [_, _]) | ("declare-fun", [_, _, _]) => {
            }
            ("declare-const", [name, kind]) => {
                let name = name.name()?;
                let kind = match kind.name()? {
                    "Int" => Sort::Int,
                    "Bool" => Sort::Bool,
                    _ => return Err("certificate kernel supports Int and Bool declarations".into()),
                };
                if matches!(name, "true" | "false")
                    || !name.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                    || !name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    || variables.insert(name.to_owned(), kind).is_some()
                {
                    return Err(format!("invalid or duplicate proof variable {name}"));
                }
            }
            ("assert", _) => {
                let Ok(("assert", [statement])) = form.prefix() else {
                    return Err("expected one assertion".into());
                };
                assertions.push(statement.clone());
            }
            ("check-sat", []) => checked = true,
            (command, _) => return Err(format!("unsupported proof command {command}")),
        }
    }
    if !checked || assertions.is_empty() {
        return Err("expected an SMT assertion and check-sat".into());
    }
    check_limit(variables.len(), VARIABLE_LIMIT, "too many proof variables")?;
    Ok((variables, assertions))
}

fn expand_assertions<const COMPACT: bool>(
    variables: &BTreeMap<String, Sort>,
    assertions: &[Expr<'_>],
    bounds: Branch,
) -> Answer<Choices> {
    let mut branches = vec![bounds];
    for statement in assertions {
        branches = meet::<COMPACT>(&branches, &boolean::<COMPACT>(statement, variables, true)?)?;
    }
    Ok(branches)
}

fn linear_query(variables: BTreeMap<String, Sort>, branches: Choices) -> Query {
    Query {
        variables,
        branches,
        independent_measured_results: false,
        text: text::Model::default(),
        structured: reduce::Model::default(),
        fixed_divisions: Vec::new(),
        divisions: Vec::new(),
    }
}

fn initial_bounds(variables: &BTreeMap<String, Sort>) -> Branch {
    variables
        .iter()
        .filter(|(_, sort)| **sort == Sort::Bool)
        .flat_map(|(name, _)| [row(name, -1, 0), row(name, 1, 1)])
        .collect()
}

fn attach_boolean_bounds<const COMPACT: bool>(
    branches: Choices,
    variables: &BTreeMap<String, Sort>,
) -> Choices {
    let mut bounded = BTreeSet::new();
    for branch in branches {
        // Unmentioned Boolean variables are free to take any Boolean value.
        // Keep their declarations for model reconstruction.
        let used: BTreeSet<_> = branch
            .iter()
            .flat_map(|row| row.coefficients.keys())
            .collect();
        let bounds = used
            .into_iter()
            .filter(|name| variables.get(*name) == Some(&Sort::Bool))
            .flat_map(|name| [row(name, -1, 0), row(name, 1, 1)])
            .collect::<Vec<_>>();
        let rows = join_rows(branch.iter().chain(&bounds));
        if !COMPACT || !inconsistent(&rows) {
            bounded.insert(
                rows.into_iter()
                    .map(|(coefficients, bound)| Row {
                        coefficients,
                        bound,
                    })
                    .collect(),
            );
        }
    }
    bounded.into_iter().collect()
}

fn row(name: &str, coefficient: i32, bound: i32) -> Row {
    Row {
        coefficients: BTreeMap::from([(name.to_owned(), coefficient.into())]),
        bound: bound.into(),
    }
}

fn truth(value: bool) -> Choices {
    if value { vec![vec![]] } else { vec![] }
}

fn check_limit<T>(length: usize, limit: usize, error: T) -> Result<(), T> {
    if length > limit { Err(error) } else { Ok(()) }
}

fn meet<const COMPACT: bool>(left: &[Branch], right: &[Branch]) -> Answer<Choices> {
    meet_pruned::<COMPACT>(left, right, |_| true)
}

fn meet_pruned<const COMPACT: bool>(
    left: &[Branch],
    right: &[Branch],
    mut keep: impl FnMut(&BTreeMap<BTreeMap<String, BigInt>, BigInt>) -> bool,
) -> Answer<Choices> {
    let mut combos = BTreeSet::new();
    for first in left {
        for second in right {
            let mut row_limits = join_rows(first.iter().chain(second));
            check_limit(row_limits.len(), ROW_LIMIT, ROW_LIMIT_ERROR)?;
            if COMPACT {
                if inconsistent(&row_limits) {
                    continue;
                }
                row_limits.remove(&BTreeMap::new());
            }
            if !keep(&row_limits) {
                continue;
            }
            combos.insert(
                row_limits
                    .into_iter()
                    .map(|(coefficients, bound)| Row {
                        coefficients,
                        bound,
                    })
                    .collect(),
            );
            check_limit(
                combos.len(),
                BRANCH_LIMIT,
                "too many Boolean proof branches",
            )?;
        }
    }
    Ok(combos.into_iter().collect())
}

fn join_rows<'a>(
    rows: impl IntoIterator<Item = &'a Row>,
) -> BTreeMap<BTreeMap<String, BigInt>, BigInt> {
    let mut limits = BTreeMap::new();
    for Row {
        coefficients,
        bound,
    } in rows
    {
        limits
            .entry(coefficients.clone())
            .and_modify(|limit: &mut BigInt| {
                if bound < limit {
                    *limit = bound.clone();
                }
            })
            .or_insert_with(|| bound.clone());
    }
    limits
}

fn inconsistent(row_limits: &BTreeMap<BTreeMap<String, BigInt>, BigInt>) -> bool {
    row_limits.iter().any(|(coefficients, bound)| {
        if coefficients.is_empty() {
            return bound < &BigInt::zero();
        }
        let opposite = coefficients
            .iter()
            .map(|(symbol, factor)| (symbol.clone(), -factor))
            .collect();
        row_limits
            .get(&opposite)
            .is_some_and(|other| bound + other < BigInt::zero())
    })
}

fn either<const COMPACT: bool>(left: Choices, right: Choices) -> Answer<Choices> {
    if COMPACT && left.iter().chain(&right).any(Vec::is_empty) {
        return Ok(truth(true));
    }
    let combined: BTreeSet<_> = left.into_iter().chain(right).collect();
    check_limit(
        combined.len(),
        BRANCH_LIMIT,
        "too many Boolean proof branches",
    )?;
    Ok(combined.into_iter().collect())
}

fn boolean<const COMPACT: bool>(
    value: &Expr<'_>,
    variables: &BTreeMap<String, Sort>,
    positive: bool,
) -> Answer<Choices> {
    if let Expr::Atom(symbol) = value {
        return match *symbol {
            "true" => Ok(truth(positive)),
            "false" => Ok(truth(!positive)),
            name if variables.get(name) == Some(&Sort::Bool) => Ok(vec![vec![if positive {
                row(name, -1, -1)
            } else {
                row(name, 1, 0)
            }]]),
            _ => Err(format!("unsupported Boolean proof term {symbol}")),
        };
    }
    let (operator, args) = value.prefix()?;
    match (operator, args) {
        ("and" | "or", terms) => {
            let conjunct = (operator == "and") == positive;
            let mut result = truth(conjunct);
            for term in terms {
                let next = boolean::<COMPACT>(term, variables, positive)?;
                result = if conjunct {
                    meet::<COMPACT>(&result, &next)?
                } else {
                    either::<COMPACT>(result, next)?
                };
            }
            Ok(result)
        }
        ("not", [operand]) => boolean::<COMPACT>(operand, variables, !positive),
        ("=>", [left, right]) => {
            let left = boolean::<COMPACT>(left, variables, !positive)?;
            let right = boolean::<COMPACT>(right, variables, positive)?;
            if positive {
                either::<COMPACT>(left, right)
            } else {
                meet::<COMPACT>(&left, &right)
            }
        }
        ("ite", [condition, yes, no]) => either::<COMPACT>(
            meet::<COMPACT>(
                &boolean::<COMPACT>(condition, variables, true)?,
                &boolean::<COMPACT>(yes, variables, positive)?,
            )?,
            meet::<COMPACT>(
                &boolean::<COMPACT>(condition, variables, false)?,
                &boolean::<COMPACT>(no, variables, positive)?,
            )?,
        ),
        (operator @ ("exists" | "forall"), [Expr::List(binders), body]) => {
            quantifier::project::<COMPACT>(operator, binders, body, variables, positive)
        }
        ("=" | "distinct", [left, right]) => {
            let equality = (operator == "=") == positive;
            if sort(left, variables)? == Sort::Bool && sort(right, variables)? == Sort::Bool {
                return either::<COMPACT>(
                    meet::<COMPACT>(
                        &boolean::<COMPACT>(left, variables, true)?,
                        &boolean::<COMPACT>(right, variables, equality)?,
                    )?,
                    meet::<COMPACT>(
                        &boolean::<COMPACT>(left, variables, false)?,
                        &boolean::<COMPACT>(right, variables, !equality)?,
                    )?,
                );
            }
            let less = compare::<COMPACT>(left, right, !equality, variables)?;
            let greater = compare::<COMPACT>(right, left, !equality, variables)?;
            if equality {
                meet::<COMPACT>(&less, &greater)
            } else {
                either::<COMPACT>(less, greater)
            }
        }
        ("<=" | "<" | ">=" | ">", [left, right]) => {
            let order = matches!(operator, "<=" | "<") == positive;
            let strict = matches!(operator, "<" | ">") == positive;
            let (left, right) = if order { (left, right) } else { (right, left) };
            compare::<COMPACT>(left, right, strict, variables)
        }
        _ => Err(format!("unsupported Boolean proof operator {operator}")),
    }
}

fn sort(value: &Expr<'_>, variables: &BTreeMap<String, Sort>) -> Answer<Sort> {
    if let Expr::Atom(name) = value {
        return Ok(
            if matches!(*name, "true" | "false") || variables.get(*name) == Some(&Sort::Bool) {
                Sort::Bool
            } else {
                Sort::Int
            },
        );
    }
    Ok(match value.prefix()? {
        ("ite", [_, yes, _]) => sort(yes, variables)?,
        (
            "and" | "or" | "not" | "=>" | "=" | "distinct" | "<" | "<=" | ">" | ">=" | "exists"
            | "forall",
            _,
        ) => Sort::Bool,
        _ => Sort::Int,
    })
}

fn compare<const COMPACT: bool>(
    left: &Expr<'_>,
    right: &Expr<'_>,
    strict: bool,
    variables: &BTreeMap<String, Sort>,
) -> Answer<Choices> {
    compare_affine::<COMPACT>(left, right, strict, variables).or_else(|error| {
        if let Ok(mut difference) = polynomial::difference(left, right, variables) {
            difference.bound = -difference.bound - i32::from(strict);
            return meet::<COMPACT>(&truth(true), &[vec![difference.tighten()]]);
        }
        let (product, below_zero) = match (left, right) {
            (product, Expr::Atom("0")) => (product, true),
            (Expr::Atom("0"), product) => (product, false),
            _ => return Err(error),
        };
        if !matches!(product.prefix(), Ok(("*", [_, _]))) {
            return Err(error);
        }
        let signs = product_signs::<COMPACT>(product, variables)?;
        let nonzero = if below_zero {
            signs.negative
        } else {
            signs.positive
        };
        if strict {
            Ok(nonzero)
        } else {
            either::<COMPACT>(nonzero, signs.zero)
        }
    })
}

struct Signs {
    positive: Choices,
    negative: Choices,
    zero: Choices,
}

fn product_signs<const COMPACT: bool>(
    term: &Expr<'_>,
    variables: &BTreeMap<String, Sort>,
) -> Answer<Signs> {
    if let Ok(("*", [left, right])) = term.prefix() {
        let left = product_signs::<COMPACT>(left, variables)?;
        let right = product_signs::<COMPACT>(right, variables)?;
        return Ok(Signs {
            positive: either::<COMPACT>(
                meet::<COMPACT>(&left.positive, &right.positive)?,
                meet::<COMPACT>(&left.negative, &right.negative)?,
            )?,
            negative: either::<COMPACT>(
                meet::<COMPACT>(&left.positive, &right.negative)?,
                meet::<COMPACT>(&left.negative, &right.positive)?,
            )?,
            zero: either::<COMPACT>(left.zero, right.zero)?,
        });
    }
    let zero = Expr::Atom("0");
    Ok(Signs {
        positive: compare_affine::<COMPACT>(&zero, term, true, variables)?,
        negative: compare_affine::<COMPACT>(term, &zero, true, variables)?,
        zero: meet::<COMPACT>(
            &compare_affine::<COMPACT>(&zero, term, false, variables)?,
            &compare_affine::<COMPACT>(term, &zero, false, variables)?,
        )?,
    })
}

fn compare_affine<const COMPACT: bool>(
    left: &Expr<'_>,
    right: &Expr<'_>,
    strict: bool,
    variables: &BTreeMap<String, Sort>,
) -> Answer<Choices> {
    let mut result = Vec::new();
    for (left_guard, left) in integer::<COMPACT>(left, variables)? {
        for (right_guard, right) in integer::<COMPACT>(right, variables)? {
            let mut difference = left.add(&right, &(-BigInt::one()));
            difference.bound = -difference.bound - i32::from(strict);
            let guard = meet::<COMPACT>(std::slice::from_ref(&left_guard), &[right_guard])?;
            result = either::<COMPACT>(
                result,
                meet::<COMPACT>(&guard, &[vec![difference.tighten()]])?,
            )?;
        }
    }
    Ok(result)
}

// An affine term reuses Row with the constant (instead of the bound) on the right.
type Pieces = Vec<(Branch, Row)>;

fn integer<const COMPACT: bool>(
    value: &Expr<'_>,
    variables: &BTreeMap<String, Sort>,
) -> Answer<Pieces> {
    if let Expr::Atom(name) = value {
        let affine = if variables.get(*name) == Some(&Sort::Int) {
            row(name, 1, 0)
        } else if name.bytes().all(|byte| byte.is_ascii_digit()) {
            Row {
                bound: name.parse().map_err(|_| "invalid SMT integer")?,
                ..Row::default()
            }
        } else {
            return Err(format!("unsupported integer proof term {name}"));
        };
        return Ok(vec![(vec![], affine)]);
    }
    match value.prefix()? {
        ("-", [operand]) => Ok(integer::<COMPACT>(operand, variables)?
            .into_iter()
            .map(|(guard, term)| (guard, term.scaled(&(-BigInt::one()))))
            .collect()),
        (operator @ ("+" | "-" | "*"), [left, right]) => {
            let left = integer::<COMPACT>(left, variables)?;
            let right = integer::<COMPACT>(right, variables)?;
            let mut result = Vec::new();
            for (left_guard, left) in &left {
                for (right_guard, right) in &right {
                    let term = match operator {
                        "+" => left.add(right, &BigInt::one()),
                        "-" => left.add(right, &(-BigInt::one())),
                        "*" if left.coefficients.is_empty() => right.scaled(&left.bound),
                        "*" if right.coefficients.is_empty() => left.scaled(&right.bound),
                        _ => return Err("nonlinear integers need a different proof theory".into()),
                    };
                    for guard in meet::<COMPACT>(
                        std::slice::from_ref(left_guard),
                        std::slice::from_ref(right_guard),
                    )? {
                        result.push((guard, term.clone()));
                        check_limit(
                            result.len(),
                            BRANCH_LIMIT,
                            "too many piecewise integer terms",
                        )?;
                    }
                }
            }
            Ok(result)
        }
        ("ite", [condition, yes, no]) => {
            let mut terms = Vec::new();
            for (positive, arm) in [(true, yes), (false, no)] {
                let guard = boolean::<COMPACT>(condition, variables, positive)?;
                if COMPACT && guard.is_empty() {
                    continue;
                }
                for (other, term) in integer::<COMPACT>(arm, variables)? {
                    for piece in meet::<COMPACT>(&guard, &[other])? {
                        if COMPACT
                            && terms
                                .iter()
                                .any(|(earlier, value)| *earlier == piece && *value == term)
                        {
                            continue;
                        }
                        terms.push((piece, term.clone()));
                        check_limit(
                            terms.len(),
                            BRANCH_LIMIT,
                            "too many piecewise integer terms",
                        )?;
                    }
                }
            }
            Ok(terms)
        }
        (operator, _) => Err(format!("unsupported integer proof operator {operator}")),
    }
}

struct Tokens<'a> {
    remainder: &'a str,
}

impl<'a> Iterator for Tokens<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        self.remainder = self.remainder.trim_start_matches(char::is_whitespace);
        let first = self.remainder.as_bytes().first()?;
        let end = if matches!(first, b'(' | b')') {
            1
        } else if *first == b'"' {
            string_end(self.remainder).unwrap_or(self.remainder.len())
        } else {
            self.remainder
                .find(|character: char| character.is_whitespace() || matches!(character, '(' | ')'))
                .unwrap_or(self.remainder.len())
        };
        let token = &self.remainder[..end];
        self.remainder = &self.remainder[end..];
        Some(token)
    }
}

fn string_end(text: &str) -> Option<usize> {
    let mut bytes = text.bytes().enumerate().skip(1).peekable();
    while let Some((offset, byte)) = bytes.next() {
        if byte == b'"' {
            if bytes.peek().is_some_and(|(_, next)| *next == b'"') {
                bytes.next();
            } else {
                return Some(offset + 1);
            }
        }
    }
    None
}

fn parse_expression<'a>(
    tokens: &mut std::iter::Peekable<Tokens<'a>>,
    interner: &mut Option<shared::Lists<'a>>,
) -> Answer<Expr<'a>> {
    let mut open: Vec<Vec<Expr<'a>>> = Vec::new();
    loop {
        let term = match tokens.next().ok_or("incomplete SMT expression")? {
            "(" => {
                check_limit(
                    open.len() + 1,
                    PARSE_DEPTH_LIMIT,
                    "SMT expression is too deeply nested",
                )?;
                open.push(Vec::new());
                continue;
            }
            ")" => {
                let items = open.pop().ok_or("unexpected SMT right parenthesis")?;
                Expr::List(match interner {
                    Some(interner) => interner.intern(items)?,
                    None => Rc::new(items),
                })
            }
            atom => Expr::Atom(atom),
        };
        if let Some(items) = open.last_mut() {
            items.push(term);
        } else {
            return Ok(term);
        }
    }
}
