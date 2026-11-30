use super::{Expr, Type};
use crate::ir::Answer;
use std::collections::BTreeSet;
use std::rc::Rc;

pub(super) const RESULT: &str = "$amber_internal_foreign_result";

#[derive(Clone)]
pub(super) struct Contract<'a> {
    pub(super) name: &'a str,
    pub(super) binds: Vec<(&'a str, Type)>,
    pub(super) relation: Rc<Expr<'a>>,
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
    if !name.starts_with("amber_foreign_") || arguments.len() != variables.len() {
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
        if !matches!(kind, Type::Scalar(_) | Type::Text)
            || argument.name()? != *label
            || *label == RESULT
            || !seen.insert(*label)
        {
            return Err("proof trigger must list each contract binder in order".into());
        }
        binds.push((*label, kind));
    }
    let mut found = false;
    let relation = replace(relation, name, &binds, &mut found)?;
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
    binders: &[(&str, Type)],
    found: &mut bool,
) -> Answer<Expr<'a>> {
    match expression {
        Expr::Atom(name) => {
            if *name == RESULT
                || *name == function
                || binders
                    .iter()
                    .any(|(label, kind)| *label == *name && *kind == Type::Text)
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
                if matches!(*op, "exists" | "forall" | "let") {
                    return Err("foreign proof contract cannot introduce local binders".into());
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
                .map(|item| replace(item, function, binders, found))
                .collect::<Answer<Vec<_>>>()
                .map(|items| Expr::List(Rc::new(items)))
        }
    }
}
