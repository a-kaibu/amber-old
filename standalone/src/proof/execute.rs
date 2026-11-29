use super::query::{Expr, parse_term};
use crate::ir::{Answer, Program};
use crate::solver::solve;
use num_bigint::BigInt;
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq)]
enum Value {
    Int(BigInt),
    Bool(bool),
    Variant(String, Vec<Value>),
}

impl Value {
    fn boolean(self) -> Answer<bool> {
        match self {
            Self::Bool(value) => Ok(value),
            _ => Err("expected a Bool expression".into()),
        }
    }

    fn integer(self) -> Answer<BigInt> {
        match self {
            Self::Int(value) => Ok(value),
            _ => Err("expected an Int expression".into()),
        }
    }
}

#[derive(Deserialize)]
struct Module {
    functions: BTreeMap<String, Option<Function>>,
}

#[derive(Deserialize)]
struct Function {
    label: Option<String>,
    parameters: Vec<Parameter>,
    layout: Layout,
    result: String,
    assumptions: String,
}

#[derive(Deserialize)]
struct Parameter {
    name: String,
    layout: Layout,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Layout {
    Scalar(String),
    Vector {
        length: usize,
        item: Box<Layout>,
    },
    Enum {
        variants: BTreeMap<String, Constructor>,
    },
}

#[derive(Deserialize)]
struct Constructor {
    symbol: String,
    fields: Vec<Layout>,
}

pub fn run(program: &Program, source: &[u8], name: &str, args: &str) -> Answer<String> {
    let bytes = program.text_entry(
        "a_verified_scalar_module",
        &[source, b"portable"],
        &mut solve,
    )?;
    let module: Module = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid verified module: {error}"))?;
    let function = module
        .functions
        .into_values()
        .flatten()
        .find(|function| function.label.as_deref() == Some(name))
        .ok_or_else(|| format!("unknown or unsupported pure entry {name}"))?;
    let args: Vec<Json> =
        serde_json::from_str(args).map_err(|_| "expected a JSON array of arguments")?;
    if args.len() != function.parameters.len() {
        return Err(format!(
            "expected {} arguments, got {}",
            function.parameters.len(),
            args.len()
        ));
    }
    let mut bindings = BTreeMap::new();
    for (index, (argument, param)) in args.into_iter().zip(function.parameters).enumerate() {
        let value = decode(argument, &param.layout)
            .map_err(|error| format!("argument {}: {error}", index + 1))?;
        bindings.insert(param.name, value);
    }
    if !evaluate(&parse_term(&function.assumptions)?, &bindings)?.boolean()? {
        return Err("argument violates refinement or precondition".into());
    }
    let value = evaluate(&parse_term(&function.result)?, &bindings)?;
    Ok(format!(
        "{{\"result\":{},\"seed\":1,\"trace\":[]}}",
        encode(value, &function.layout)?
    ))
}

fn decode(input: Json, layout: &Layout) -> Answer<Value> {
    match layout {
        Layout::Scalar(sort) => match (input, sort.as_str()) {
            (Json::Number(value), "Int") => value
                .to_string()
                .parse()
                .map(Value::Int)
                .map_err(|_| "expected an Int".into()),
            (Json::Bool(value), "Bool") => Ok(Value::Bool(value)),
            _ => Err(format!("expected {sort}")),
        },
        Layout::Enum { variants } => {
            let (tag, fields) = variant_fields(input)?;
            let constructor = variants
                .get(&tag)
                .ok_or_else(|| format!("unknown variant {tag}"))?;
            if fields.len() != constructor.fields.len() {
                return Err(format!(
                    "expected {} fields for {tag}",
                    constructor.fields.len()
                ));
            }
            let values = fields
                .into_iter()
                .zip(&constructor.fields)
                .map(|(field, layout)| decode(field, layout))
                .collect::<Answer<_>>()?;
            Ok(Value::Variant(constructor.symbol.clone(), values))
        }
        Layout::Vector { length, item } => {
            let (tag, fields) = variant_fields(input)?;
            if tag != "Items" || fields.len() != *length {
                return Err(format!("expected Items with {length} fields"));
            }
            fields
                .into_iter()
                .rev()
                .try_fold(Value::Bool(false), |tail, raw| {
                    Ok(Value::Variant(
                        "amber_both".into(),
                        vec![decode(raw, item)?, tail],
                    ))
                })
        }
    }
}

fn variant_fields(raw: Json) -> Answer<(String, Vec<Json>)> {
    match raw {
        Json::String(tag) => Ok((tag, Vec::new())),
        Json::Object(mut object) if object.len() == 2 => {
            match (object.remove("tag"), object.remove("values")) {
                (Some(Json::String(tag)), Some(Json::Array(fields))) if !fields.is_empty() => {
                    Ok((tag, fields))
                }
                _ => Err("expected a tag with nonempty variant fields".into()),
            }
        }
        _ => Err("expected a variant tag or object".into()),
    }
}

fn encode(value: Value, layout: &Layout) -> Answer<Json> {
    match (value, layout) {
        (Value::Bool(value), Layout::Scalar(sort)) if sort == "Bool" => Ok(Json::Bool(value)),
        (Value::Int(value), Layout::Scalar(sort)) if sort == "Int" => {
            serde_json::from_str(&value.to_string()).map_err(|error| error.to_string())
        }
        (Value::Variant(symbol, fields), Layout::Enum { variants }) => {
            let (tag, constructor) = variants
                .iter()
                .find(|(_, variant)| variant.symbol == symbol)
                .ok_or("unexpected verified result variant")?;
            if fields.len() != constructor.fields.len() {
                return Err("incorrect verified result arity".into());
            }
            if fields.is_empty() {
                return Ok(Json::String(tag.clone()));
            }
            let values = fields
                .into_iter()
                .zip(&constructor.fields)
                .map(|(field, layout)| encode(field, layout))
                .collect::<Answer<Vec<_>>>()?;
            Ok(json!({"tag": tag, "values": values}))
        }
        (mut value, Layout::Vector { length, item }) => {
            let mut result = Vec::with_capacity(*length);
            for _ in 0..*length {
                let Value::Variant(symbol, mut fields) = value else {
                    return Err("invalid verified vector value".into());
                };
                if symbol != "amber_both" || fields.len() != 2 {
                    return Err("invalid verified vector field".into());
                }
                value = fields.pop().expect("two vector fields");
                result.push(encode(fields.pop().expect("first vector field"), item)?);
            }
            if value != Value::Bool(false) {
                return Err("invalid verified vector terminator".into());
            }
            if result.is_empty() {
                return Ok(Json::String("Items".into()));
            }
            Ok(json!({"tag":"Items", "values": result}))
        }
        _ => Err("verified result has an unexpected type".into()),
    }
}

fn constructor(symbol: &str) -> bool {
    symbol.starts_with("variant$")
        || matches!(
            symbol,
            "amber_both" | "amber_some" | "amber_none" | "amber_ok" | "amber_err"
        )
}

fn constructor_of<'a>(term: &'a Expr<'a>) -> Option<&'a str> {
    match term {
        Expr::Atom(symbol) if constructor(symbol) => Some(symbol),
        Expr::List(items) => match items.as_slice() {
            [Expr::Atom("as"), Expr::Atom(symbol), _] if constructor(symbol) => Some(symbol),
            [head, ..] => constructor_of(head),
            _ => None,
        },
        _ => None,
    }
}

fn evaluate(term: &Expr<'_>, bindings: &BTreeMap<String, Value>) -> Answer<Value> {
    if let Expr::Atom(name) = term {
        if let Some(value) = bindings.get(*name) {
            return Ok(value.clone());
        }
        return match *name {
            "true" => Ok(Value::Bool(true)),
            "false" => Ok(Value::Bool(false)),
            symbol if constructor(symbol) => Ok(Value::Variant(symbol.into(), Vec::new())),
            _ => name
                .parse()
                .map(Value::Int)
                .map_err(|_| format!("unknown verified term {name}")),
        };
    }
    if let Expr::List(items) = term
        && let [Expr::List(head), args @ ..] = items.as_slice()
    {
        return match (head.as_slice(), args) {
            ([Expr::Atom("_"), Expr::Atom("is"), Expr::Atom(tag)], [subject]) => Ok(Value::Bool(
                matches!(evaluate(subject, bindings)?, Value::Variant(symbol, _) if symbol == *tag),
            )),
            ([Expr::Atom("as"), Expr::Atom(symbol), _], _) if constructor(symbol) => {
                construct(symbol, args, bindings)
            }
            _ => Err("unsupported qualified proof operator".into()),
        };
    }
    let (operator, args) = term.prefix()?;
    let value = match (operator, args) {
        ("as", [Expr::Atom(symbol), _]) if constructor(symbol) => {
            Value::Variant((*symbol).into(), Vec::new())
        }
        (operator, args) if constructor(operator) => return construct(operator, args, bindings),
        ("ite", [condition, yes, no]) => {
            let selected = if evaluate(condition, bindings)?.boolean()? {
                yes
            } else {
                no
            };
            return evaluate(selected, bindings);
        }
        ("not", [inner]) => Value::Bool(!evaluate(inner, bindings)?.boolean()?),
        ("-", [inner]) => Value::Int(-evaluate(inner, bindings)?.integer()?),
        ("and" | "or" | "=>", [left, right]) => {
            let first = evaluate(left, bindings)?.boolean()?;
            match operator {
                "and" if !first => Value::Bool(false),
                "or" if first => Value::Bool(true),
                "=>" if !first => Value::Bool(true),
                _ => Value::Bool(evaluate(right, bindings)?.boolean()?),
            }
        }
        ("=" | "distinct", [left, right]) => {
            let left = evaluate(left, bindings)?;
            let equal = if matches!(&left, Value::Variant(symbol, _) if constructor_of(right).is_some_and(|other| other != symbol))
            {
                false
            } else {
                left == evaluate(right, bindings)?
            };
            Value::Bool(equal == (operator == "="))
        }
        (selector, [subject]) => return field(selector, evaluate(subject, bindings)?),
        (_, [left, right]) => {
            let left = evaluate(left, bindings)?.integer()?;
            let right = evaluate(right, bindings)?.integer()?;
            match operator {
                "+" => Value::Int(left + right),
                "-" => Value::Int(left - right),
                "*" => Value::Int(left * right),
                "<" => Value::Bool(left < right),
                "<=" => Value::Bool(left <= right),
                ">" => Value::Bool(left > right),
                ">=" => Value::Bool(left >= right),
                _ => return Err(format!("unsupported verified operation {operator}")),
            }
        }
        _ => return Err(format!("unsupported verified operation {operator}")),
    };
    Ok(value)
}

fn construct(symbol: &str, args: &[Expr<'_>], bindings: &BTreeMap<String, Value>) -> Answer<Value> {
    let fields = args
        .iter()
        .map(|arg| evaluate(arg, bindings))
        .collect::<Answer<_>>()?;
    Ok(Value::Variant(symbol.into(), fields))
}

fn field(name: &str, subject: Value) -> Answer<Value> {
    let Value::Variant(symbol, fields) = subject else {
        return Err(format!("selector {name} requires a variant"));
    };
    let index = match (name, symbol.as_str()) {
        ("amber_left", "amber_both")
        | ("amber_option_value", "amber_some")
        | ("amber_ok_value", "amber_ok")
        | ("amber_err_value", "amber_err") => 0,
        ("amber_right", "amber_both") => 1,
        (name, symbol) => {
            let prefix = symbol
                .strip_prefix("variant$")
                .ok_or_else(|| format!("invalid selector {name} for {symbol}"))?;
            let (kind_and_tag, index) = name
                .strip_prefix("field$")
                .and_then(|path| path.rsplit_once('$'))
                .ok_or_else(|| format!("invalid selector {name}"))?;
            if prefix != kind_and_tag {
                return Err(format!("invalid selector {name} for {symbol}"));
            }
            index
                .parse()
                .map_err(|_| format!("invalid field index for {name}"))?
        }
    };
    fields
        .into_iter()
        .nth(index)
        .ok_or_else(|| format!("missing field {name}"))
}
