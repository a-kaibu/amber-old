use super::{
    BRANCH_LIMIT, Branch, Choices, Expr, ROW_LIMIT, Row, Sort, boolean, check_limit, either, meet,
    row, truth,
};
use crate::ir::Answer;
use num_traits::{One, Signed};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn project<const COMPACT: bool>(
    operator: &str,
    binders: &[Expr<'_>],
    body: &Expr<'_>,
    variables: &BTreeMap<String, Sort>,
    positive: bool,
) -> Answer<Choices> {
    let mut lexical = variables.clone();
    let mut bound = Vec::new();
    let mut bool_domain = Vec::new();
    for binder in binders {
        let Expr::List(parts) = binder else {
            return Err("invalid proof binder".into());
        };
        let [Expr::Atom(name), Expr::Atom(kind)] = parts.as_slice() else {
            return Err("invalid proof binder sort".into());
        };
        let sort = match *kind {
            "Int" => Sort::Int,
            "Bool" => Sort::Bool,
            _ => return Err(format!("unsupported quantified proof sort {kind}")),
        };
        if lexical.insert((*name).into(), sort).is_some() {
            return Err(format!("shadowed proof binder {name}"));
        }
        bound.push(*name);
        if sort == Sort::Bool {
            bool_domain.extend([row(name, -1, 0), row(name, 1, 1)]);
        }
    }
    check_limit(
        lexical.len(),
        ROW_LIMIT,
        "too many quantified proof variables",
    )?;

    let is_exists = operator == "exists";
    let formula = boolean::<COMPACT>(body, &lexical, is_exists)?;
    let mut possible = BTreeSet::new();
    for mut branch in meet::<COMPACT>(&formula, &[bool_domain])? {
        for variable in &bound {
            branch = eliminate(branch, variable)?;
        }
        if !branch
            .iter()
            .any(|row| row.coefficients.is_empty() && row.bound.is_negative())
        {
            possible.insert(branch);
        }
    }
    let possible = possible.into_iter().collect();
    if positive == is_exists {
        Ok(possible)
    } else {
        complement::<COMPACT>(possible)
    }
}

fn eliminate(branch: Branch, variable: &str) -> Answer<Branch> {
    let mut unaffected = BTreeSet::new();
    let mut lower = Vec::new();
    let mut upper = Vec::new();
    for row in &branch {
        match row.coefficients.get(variable) {
            Some(scale) if scale.is_positive() => upper.push((scale, row)),
            Some(scale) => lower.push((-scale, row)),
            None => {
                unaffected.insert(row.clone());
            }
        }
    }
    for (up_factor, up) in upper {
        for (low_factor, low) in &lower {
            // When at least one bound is integral, the rounded lower bound and
            // rounded upper bound meet exactly when their real-valued bounds meet.
            if !up_factor.is_one() && !low_factor.is_one() {
                return Err("quantified Int bound needs a unit coefficient on one side".into());
            }
            let clause: Row = up.scaled(low_factor).add(low, up_factor).tighten();
            if !clause.coefficients.is_empty() || clause.bound.is_negative() {
                unaffected.insert(clause);
            }
            check_limit(
                unaffected.len(),
                ROW_LIMIT,
                "quantifier elimination exceeded the row limit",
            )?;
        }
    }
    Ok(unaffected.into_iter().collect())
}

fn complement<const COMPACT: bool>(branches: Choices) -> Answer<Choices> {
    let mut result = truth(true);
    for branch in branches {
        let mut alternatives = truth(false);
        for row in branch {
            let mut reversed = row.scaled(&(-num_bigint::BigInt::one()));
            reversed.bound -= 1;
            alternatives = either::<COMPACT>(alternatives, vec![vec![reversed.tighten()]])?;
        }
        check_limit(
            alternatives.len(),
            BRANCH_LIMIT,
            "negated quantifier exceeded the branch limit",
        )?;
        result = meet::<COMPACT>(&result, &alternatives)?;
    }
    Ok(result)
}
