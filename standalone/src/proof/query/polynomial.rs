use super::{Expr, Row, Sort};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_traits::{One, Zero};
use std::collections::BTreeMap;

const MAX_TERMS: usize = 256;
const MAX_DEGREE: usize = 16;
const MAX_PRODUCTS: usize = 8192;
const MAX_COEFFICIENT_BITS: u64 = 16_384;

type Terms<'a> = BTreeMap<Vec<&'a str>, BigInt>;

pub(super) fn difference(
    left: &Expr<'_>,
    right: &Expr<'_>,
    variables: &BTreeMap<String, Sort>,
) -> Answer<Row> {
    let mut budget = MAX_PRODUCTS;
    let left = parse(left, variables, &mut budget)?;
    let right = parse(right, variables, &mut budget)?;
    let difference = combine(left, right, true)?;
    let mut row = Row::default();
    for (monomial, coefficient) in difference {
        match monomial.as_slice() {
            [] => row.bound = coefficient,
            [variable] => {
                row.coefficients.insert((*variable).to_owned(), coefficient);
            }
            _ => return Err("nonlinear terms remain after polynomial normalization".into()),
        }
    }
    Ok(row)
}

fn parse<'a>(
    term: &Expr<'a>,
    variables: &BTreeMap<String, Sort>,
    budget: &mut usize,
) -> Answer<Terms<'a>> {
    if let Expr::Atom(name) = term {
        if variables.get(*name) == Some(&Sort::Int) {
            return Ok(Terms::from([(vec![*name], BigInt::one())]));
        }
        if !name.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(format!("unsupported polynomial atom {name}"));
        }
        let number: BigInt = name.parse().map_err(|_| "invalid polynomial numeral")?;
        if number.bits() > MAX_COEFFICIENT_BITS {
            return Err("polynomial numeral exceeds the coefficient limit".into());
        }
        return Ok(if number.is_zero() {
            Terms::new()
        } else {
            Terms::from([(Vec::new(), number)])
        });
    }
    let (operator, operands) = term.prefix()?;
    match (operator, operands) {
        ("-", [operand]) => {
            let mut value = parse(operand, variables, budget)?;
            for coefficient in value.values_mut() {
                *coefficient = -&*coefficient;
            }
            Ok(value)
        }
        ("+" | "-" | "*", [left, right]) => {
            let left = parse(left, variables, budget)?;
            let right = parse(right, variables, budget)?;
            if operator == "*" {
                multiply(left, right, budget)
            } else {
                combine(left, right, operator == "-")
            }
        }
        _ => Err(format!("unsupported polynomial operation {operator}")),
    }
}

fn combine<'a>(mut left: Terms<'a>, right: Terms<'a>, subtract: bool) -> Answer<Terms<'a>> {
    for (term, coefficient) in right {
        let coefficient = if subtract { -coefficient } else { coefficient };
        *left.entry(term).or_default() += coefficient;
    }
    checked(left)
}

fn multiply<'a>(left: Terms<'a>, right: Terms<'a>, budget: &mut usize) -> Answer<Terms<'a>> {
    *budget = budget
        .checked_sub(left.len() * right.len())
        .ok_or("polynomial expansion limit exceeded")?;
    let mut product = Terms::new();
    for (left_term, left_factor) in &left {
        for (right_term, right_factor) in &right {
            if left_term.len() + right_term.len() > MAX_DEGREE {
                return Err("polynomial degree limit exceeded".into());
            }
            let mut term = left_term.clone();
            term.extend(right_term);
            term.sort_unstable();
            *product.entry(term).or_default() += left_factor * right_factor;
        }
    }
    checked(product)
}

fn checked(mut terms: Terms<'_>) -> Answer<Terms<'_>> {
    terms.retain(|_, coefficient| !coefficient.is_zero());
    if terms.len() > MAX_TERMS {
        return Err("polynomial term limit exceeded".into());
    }
    if terms
        .values()
        .any(|coefficient| coefficient.bits() > MAX_COEFFICIENT_BITS)
    {
        return Err("polynomial coefficient limit exceeded".into());
    }
    Ok(terms)
}
