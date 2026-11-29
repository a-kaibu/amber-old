use super::{Executable, Function, Json, Layout};
use crate::ir::{Answer, Program};
use serde_json::json;
use std::collections::BTreeSet;

impl Executable {
    pub fn scalar_program(&self) -> Answer<Program> {
        let mut entries = self.0.functions.iter().filter_map(|(name, function)| {
            let label = function.as_ref()?.label.as_deref()?;
            (label == "main" || label.ends_with(".main")).then_some(name.as_str())
        });
        let entry = entries
            .next()
            .ok_or("a verified AOT project needs a public main() -> Bool")?;
        if entries.next().is_some() {
            return Err("multiple public main functions in verified AOT project".into());
        }
        let mut next = vec![entry.to_owned()];
        let mut visited = BTreeSet::new();
        let mut declarations = Vec::new();
        while let Some(name) = next.pop() {
            if !visited.insert(name.clone()) {
                continue;
            }
            let function = self
                .0
                .functions
                .get(&name)
                .and_then(Option::as_ref)
                .ok_or_else(|| format!("missing AOT body {name}"))?;
            declarations.push(
                declare(entry, &name, function, &mut next)
                    .map_err(|error| format!("E_AOT_LOWER: {name}: {error}"))?,
            );
        }
        let module = json!(["amber-ir-v1", "verified", "application", declarations]);
        let bytes = serde_json::to_vec(&module).map_err(|error| error.to_string())?;
        Program::read(&bytes)
    }
}

fn declare(entry: &str, name: &str, function: &Function, work: &mut Vec<String>) -> Answer<Json> {
    if function.foreign.is_some() || function.scenario.is_some() || !function.effects.is_empty() {
        return Err("direct scalar builds require pure functions".into());
    }
    let parameters = function
        .parameters
        .iter()
        .map(|parameter| Ok(json!([parameter.name, scalar_kind(&parameter.layout)?])))
        .collect::<Answer<Vec<_>>>()?;
    let body = function
        .body
        .iter()
        .map(|statement| {
            let [tag, operands @ ..] = array(statement)? else {
                return Err("missing verified statement".into());
            };
            match (tag.as_str(), operands) {
                (Some("return"), [value]) => Ok(json!(["return", expr(entry, value, work)?])),
                (Some("let"), [name, value]) => Ok(json!(["let", name, expr(entry, value, work)?])),
                _ => Err("unsupported verified statement".into()),
            }
        })
        .collect::<Answer<Vec<_>>>()?;
    Ok(json!([
        "fn",
        symbol(entry, name),
        parameters,
        scalar_kind(&function.layout)?,
        body
    ]))
}

fn expr(entry: &str, value: &Json, work: &mut Vec<String>) -> Answer<Json> {
    if value.is_boolean() {
        return Ok(value.clone());
    }
    let [tag, operands @ ..] = array(value)? else {
        return Err("missing verified expression".into());
    };
    let operator = tag.as_str().ok_or("missing verified operator")?;
    match (operator, operands) {
        ("var", [name]) => Ok(json!(["get", name])),
        ("int", [_]) => Ok(value.clone()),
        ("call", [name, args @ ..]) => {
            let name = name.as_str().ok_or("missing callee name")?;
            work.push(name.to_owned());
            let mut call = vec![json!("call"), json!(["get", symbol(entry, name)])];
            call.extend(expressions(entry, args, work)?);
            Ok(Json::Array(call))
        }
        (
            "choose" | "!" | "-" | "+" | "*" | "<" | "<=" | ">" | ">=" | "==" | "!=" | "&&" | "||",
            _,
        ) => {
            let mut expression = vec![tag.clone()];
            expression.extend(expressions(entry, operands, work)?);
            Ok(Json::Array(expression))
        }
        _ => Err(format!("unsupported direct scalar operator {operator}")),
    }
}

fn expressions(entry: &str, values: &[Json], work: &mut Vec<String>) -> Answer<Vec<Json>> {
    values
        .iter()
        .map(|value| expr(entry, value, work))
        .collect()
}

fn array(value: &Json) -> Answer<&[Json]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or("invalid node in verified execution plan".into())
}

fn scalar_kind(layout: &Layout) -> Answer<&str> {
    match layout {
        Layout::Scalar(kind) if matches!(kind.as_str(), "Int" | "Bool") => Ok(kind),
        _ => Err("direct scalar builds support Bool and bounded Int layouts".into()),
    }
}

fn symbol<'a>(entry: &str, name: &'a str) -> &'a str {
    if entry == name { "a_main" } else { name }
}
