use super::{Expr, Type};
use crate::ir::Answer;
use std::collections::BTreeSet;
use std::rc::Rc;

pub(super) const RESULT: &str = "$amber_internal_foreign_result";
pub(super) const MEASURED: &str = "amber_measured_";

#[derive(Clone)]
pub(super) struct Contract<'a> {
    pub(super) name: &'a str,
    pub(super) binds: Vec<(&'a str, Expr<'a>)>,
    pub(super) relation: Rc<Expr<'a>>,
}

impl Contract<'_> {
    pub(super) fn measured(&self) -> bool {
        self.name.starts_with(MEASURED)
    }
}

pub(super) fn parse<'a>(formula: &Expr<'a>) -> Answer<Option<Contract<'a>>> {
    let Ok(("forall", [Expr::List(variables), annotated])) = formula.prefix() else {
        return Ok(None);
    };
    let Ok(("!", [relation, Expr::Atom(":pattern"), Expr::List(patterns)])) = annotated.prefix()
    else {
        return Ok(None);
    };
    let [pattern] = patterns.as_slice() else {
        return Err("expected one proof contract pattern".into());
    };
    let (name, arguments) = pattern.prefix()?;
    let measured = name.starts_with(MEASURED);
    if !(measured || name.starts_with("amber_foreign_")) || arguments.len() != variables.len() {
        return Err("unsupported proof contract trigger".into());
    }
    let mut seen = BTreeSet::new();
    let mut binds = Vec::with_capacity(variables.len());
    for (variable, argument) in variables.iter().zip(arguments) {
        let Expr::List(binding) = variable else {
            return Err("invalid contract binder".into());
        };
        let [Expr::Atom(label), annotation] = binding.as_slice() else {
            return Err("invalid contract binder".into());
        };
        let kind = Type::parse(annotation);
        let supported = matches!(kind, Type::Scalar(_) | Type::Text)
            || (measured && kind == Type::Other);
        if !supported
            || argument.name()? != *label
            || *label == RESULT
            || !seen.insert(*label)
        {
            return Err("proof trigger must list each contract binder in order".into());
        }
        binds.push((*label, annotation.clone()));
    }
    let mut found = false;
    let relation = replace(relation, name, &binds, measured, &mut found)?;
    if !found {
        return Err("foreign contract does not constrain its return value".into());
    }
    Ok(Some(Contract {
        name,
        binds,
        relation: Rc::new(relation),
    }))
}

fn replace<'a>(
    expression: &Expr<'a>,
    function: &str,
    binders: &[(&'a str, Expr<'a>)],
    measured: bool,
    found: &mut bool,
) -> Answer<Expr<'a>> {
    match expression {
        Expr::Atom(name) => {
            if *name == RESULT
                || *name == function
                || (!measured
                    && binders
                        .iter()
                        .any(|(label, layout)| *label == *name && Type::parse(layout) == Type::Text))
            {
                return Err(
                    "foreign proof site and function can occur only in the checked application"
                        .into(),
                );
            }
            Ok(Expr::Atom(name))
        }
        Expr::List(items) => {
            if let Some(Expr::Atom(op)) = items.first() {
                if matches!(*op, "exists" | "forall") || (!measured && *op == "let") {
                    return Err("unsupported local binder in proof contract".into());
                }
                if *op == "let" {
                    let [_, Expr::List(locals), _] = items.as_slice() else {
                        return Err("invalid measured proof let".into());
                    };
                    for local in locals.iter() {
                        let Expr::List(binding) = local else {
                            return Err("invalid measured proof let binding".into());
                        };
                        let [Expr::Atom(label), _] = binding.as_slice() else {
                            return Err("invalid measured proof let binding".into());
                        };
                        if *label == RESULT
                            || *label == function
                            || binders.iter().any(|(bound, _)| bound == label)
                        {
                            return Err("measured proof let shadows a contract binding".into());
                        }
                    }
                }
                if *op == function {
                    let args = &items[1..];
                    if args.len() != binders.len()
                        || args
                            .iter()
                            .zip(binders)
                            .any(|(actual, (expected, _))| actual.name().ok() != Some(*expected))
                    {
                        return Err(
                            "foreign contract refers to an application outside its proof trigger"
                                .into(),
                        );
                    }
                    *found = true;
                    return Ok(Expr::Atom(RESULT));
                }
            }
            items
                .iter()
                .map(|item| replace(item, function, binders, measured, found))
                .collect::<Answer<Vec<_>>>()
                .map(|items| Expr::List(Rc::new(items)))
        }
    }
}
