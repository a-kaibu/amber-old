use super::simulation::{Simulation, scalar_json};
use super::{Foreign, Function, Json, Module, Value, evaluate, parse_term};
use crate::ir::Answer;
use num_bigint::BigInt;
use std::collections::BTreeMap;

#[cfg(not(target_family = "wasm"))]
mod isolated;

type Bindings = BTreeMap<String, Value>;

enum Return<'a> {
    Value(Value),
    Call(&'a Function, Vec<Value>),
}

impl Return<'_> {
    fn value(self) -> Answer<Value> {
        match self {
            Self::Value(value) => Ok(value),
            Self::Call(..) => Err("unexpected tail call outside a function return".into()),
        }
    }
}

pub(super) struct Interpreter<'a, 'replay> {
    module: &'a Module,
    simulation: &'a mut Simulation<'replay>,
    fuel: usize,
}

impl<'a, 'replay> Interpreter<'a, 'replay> {
    pub(super) fn new(module: &'a Module, simulation: &'a mut Simulation<'replay>) -> Self {
        Self {
            module,
            simulation,
            fuel: 10_000_000,
        }
    }

    pub(super) fn invoke(
        &mut self,
        mut function: &'a Function,
        mut args: Vec<Value>,
        depth: usize,
    ) -> Answer<Value> {
        loop {
            if args.len() != function.parameters.len() {
                return Err("invalid verified call arity".into());
            }
            let mut bindings = function
                .parameters
                .iter()
                .zip(&args)
                .map(|(parameter, value)| (parameter.name.clone(), value.clone()))
                .collect::<Bindings>();
            if !evaluate(&parse_term(&function.domain)?, &bindings)?.boolean()?
                || !self
                    .expression(&function.requires, &bindings, depth)?
                    .boolean()?
            {
                return Err("E_PRECONDITION: argument violates refinement or precondition".into());
            }
            if let Some(foreign) = &function.foreign {
                let name = function
                    .trace_name
                    .as_deref()
                    .ok_or("missing foreign trace name")?;
                return self.foreign(name, foreign, args, &mut bindings, depth);
            }
            match self.body(&function.body, &mut bindings, depth, true)? {
                Return::Value(value) => return Ok(value),
                Return::Call(callee, arguments) => {
                    function = callee;
                    args = arguments;
                }
            }
        }
    }

    fn foreign(
        &mut self,
        name: &str,
        foreign: &Foreign,
        args: Vec<Value>,
        bindings: &mut Bindings,
        depth: usize,
    ) -> Answer<Value> {
        if args.len() != foreign.inputs.len()
            || !args
                .iter()
                .zip(&foreign.inputs)
                .all(|(arg, abi)| fits_abi(arg, abi, true))
        {
            return Err(format!(
                "E_FOREIGN_RANGE: arguments violate Go ABI of {name}"
            ));
        }
        let arguments = args.iter().map(scalar_json).collect::<Answer<Vec<_>>>()?;
        let value = match replayed_foreign(self.simulation, name, &arguments)? {
            Some(value) => value,
            None => {
                if let Some(name) = &foreign.provider {
                    let provider = self
                        .module
                        .functions
                        .get(name)
                        .and_then(Option::as_ref)
                        .ok_or_else(|| {
                            format!("E_FOREIGN_PROVIDER: missing implementation {name}")
                        })?;
                    self.invoke(provider, args, depth + 1)?
                } else {
                    let entry = foreign.portable_entry()?.ok_or_else(|| {
                        format!(
                            "E_FOREIGN_LINK: no portable implementation for {}.{}",
                            foreign.module, foreign.symbol
                        )
                    })?;
                    let arguments = args
                        .into_iter()
                        .map(Value::integer)
                        .collect::<Answer<Vec<_>>>()?;
                    Value::Int(crate::portable_host::run(entry, arguments)?)
                }
            }
        };
        bindings.insert("a_result".into(), value.clone());
        if !fits_abi(&value, &foreign.output, false)
            || !evaluate(&parse_term(&foreign.domain)?, bindings)?.boolean()?
            || !self
                .expression(&foreign.ensures, bindings, depth)?
                .boolean()?
        {
            return Err(format!(
                "E_FOREIGN_POSTCONDITION: result violates ABI, refinement or contract of {name}"
            ));
        }
        self.simulation
            .record(name, arguments, scalar_json(&value)?);
        Ok(value)
    }

    fn body(
        &mut self,
        statements: &[Json],
        bindings: &mut Bindings,
        depth: usize,
        tail: bool,
    ) -> Answer<Return<'a>> {
        for statement in statements {
            if let Some(result) = self.step_statement(statement, bindings, depth, tail)? {
                return Ok(result);
            }
        }
        Err("verified body did not return a value".into())
    }

    fn statement(
        &mut self,
        statement: &Json,
        bindings: &mut Bindings,
        depth: usize,
    ) -> Answer<Option<Value>> {
        self.step_statement(statement, bindings, depth, false)?
            .map(Return::value)
            .transpose()
    }

    fn step_statement(
        &mut self,
        statement: &Json,
        bindings: &mut Bindings,
        depth: usize,
        tail: bool,
    ) -> Answer<Option<Return<'a>>> {
        match node(statement)? {
            ("let", [name, expression]) => {
                let value = self.expression(expression, bindings, depth)?;
                bindings.insert(string(name)?.into(), value);
                Ok(None)
            }
            ("return", [expression]) => self.eval(expression, bindings, depth, tail).map(Some),
            (op, _) => Err(format!("invalid verified statement {op}")),
        }
    }

    fn values(
        &mut self,
        expressions: &[Json],
        scope: &Bindings,
        depth: usize,
    ) -> Answer<Vec<Value>> {
        expressions
            .iter()
            .map(|expr| self.expression(expr, scope, depth))
            .collect()
    }

    fn expression(&mut self, expression: &Json, scope: &Bindings, depth: usize) -> Answer<Value> {
        self.eval(expression, scope, depth, false)?.value()
    }

    fn eval(
        &mut self,
        expression: &Json,
        scope: &Bindings,
        depth: usize,
        tail: bool,
    ) -> Answer<Return<'a>> {
        self.fuel = self
            .fuel
            .checked_sub(1)
            .ok_or("E_RUN_LIMIT: expression budget exhausted")?;
        if depth >= 256 {
            return Err("E_RUN_LIMIT: expression nesting exceeds 256".into());
        }
        if let Json::Bool(value) = expression {
            return Ok(Return::Value(Value::Bool(*value)));
        }
        let (op, args) = node(expression)?;
        let next = depth + 1;
        let value = match (op, args) {
            ("int", [value]) => Value::Int(
                string(value)?
                    .parse()
                    .map_err(|_| "invalid verified integer")?,
            ),
            ("text", [value]) => Value::Text(
                crate::text::unquote(string(value)?.as_bytes())
                    .ok_or("invalid verified String literal")?
                    .into(),
            ),
            ("text-concat", [left, right]) => self
                .expression(left, scope, next)?
                .concatenate(self.expression(right, scope, next)?)?,
            ("text-length", [value]) => {
                Value::Int(self.expression(value, scope, next)?.byte_length()?)
            }
            ("text-byte", [value, index]) => {
                let value = self.expression(value, scope, next)?;
                let index = self.expression(index, scope, next)?.integer()?;
                Value::Int(value.byte_at(index)?)
            }
            ("text-octet", [value]) => {
                let value = self.expression(value, scope, next)?.integer()?;
                Value::Text([crate::value::checked_octet(&value)?].into())
            }
            ("text-slice", [value, first, last]) => {
                let value = self.expression(value, scope, next)?;
                let first = self.expression(first, scope, next)?.integer()?;
                let last = self.expression(last, scope, next)?.integer()?;
                value.byte_slice(first, last, false)?
            }
            ("var", [name]) => scope
                .get(string(name)?)
                .cloned()
                .ok_or("unknown verified variable")?,
            ("choose", [condition, yes, no]) => {
                let branch = if self.expression(condition, scope, next)?.boolean()? {
                    yes
                } else {
                    no
                };
                return self.eval(branch, scope, next, tail);
            }
            ("&&" | "||", [left, right]) => {
                let lhs = self.expression(left, scope, next)?.boolean()?;
                if lhs == (op == "||") {
                    return Ok(Return::Value(Value::Bool(lhs)));
                }
                Value::Bool(self.expression(right, scope, next)?.boolean()?)
            }
            ("!", [inner]) => Value::Bool(!self.expression(inner, scope, next)?.boolean()?),
            ("-", [inner]) => Value::Int(-self.expression(inner, scope, next)?.integer()?),
            ("call", [name, args @ ..]) => {
                let callee = self
                    .module
                    .functions
                    .get(string(name)?)
                    .and_then(Option::as_ref)
                    .ok_or("unknown verified callee")?;
                let args = self.values(args, scope, next)?;
                if tail {
                    return Ok(Return::Call(callee, args));
                }
                return self.invoke(callee, args, next).map(Return::Value);
            }
            ("inline", [names, args, body]) => {
                let args = self.values(list(args)?, scope, next)?;
                let mut bindings = Bindings::new();
                bind_fields(&mut bindings, list(names)?, args)?;
                return self.body(list(body)?, &mut bindings, next, tail);
            }
            ("variant", [tag, fields @ ..]) | ("typed-variant", [_, tag, fields @ ..]) => {
                Value::Variant(string(tag)?.into(), self.values(fields, scope, next)?)
            }
            ("vector", elements) | ("typed-vector", [_, elements @ ..]) => {
                pack_vector(self.values(elements, scope, next)?)
            }
            ("match" | "match-vector", [subject, arms]) => {
                let subject = self.expression(subject, scope, next)?;
                return self.match_value(subject, list(arms)?, op == "match-vector", scope, next, tail);
            }
            ("at", [subject, index]) => {
                let fields = unpack_vector(self.expression(subject, scope, next)?)?;
                let index = self.expression(index, scope, next)?.integer()?;
                let position = usize::try_from(index).map_err(|_| "vector index out of bounds")?;
                fields
                    .into_iter()
                    .nth(position)
                    .ok_or("vector index out of bounds")?
            }
            ("replace-at", [subject, index, replacement]) => {
                let mut fields = unpack_vector(self.expression(subject, scope, next)?)?;
                let index = self.expression(index, scope, next)?.integer()?;
                let replacement = self.expression(replacement, scope, next)?;
                let position = usize::try_from(index).map_err(|_| "vector index out of bounds")?;
                *fields
                    .get_mut(position)
                    .ok_or("vector index out of bounds")? = replacement;
                pack_vector(fields)
            }
            ("concat", [left, right]) => {
                let mut fields = unpack_vector(self.expression(left, scope, next)?)?;
                fields.extend(unpack_vector(self.expression(right, scope, next)?)?);
                pack_vector(fields)
            }
            ("parallel", [left, right]) => {
                return self.parallel([list(left)?, list(right)?], scope, next).map(Return::Value);
            }
            ("state" | "old_state", [key]) => {
                let key = self.expression(key, scope, next)?.integer()?;
                Value::Int(self.simulation.stored(&key))
            }
            ("effect", [name, args @ ..]) => {
                let args = self.values(args, scope, next)?;
                return self.simulation.effect(string(name)?, args).map(Return::Value);
            }
            (op, [left, right]) => {
                let left = self.expression(left, scope, next)?;
                let right = self.expression(right, scope, next)?;
                return binary(op, left, right).map(Return::Value);
            }
            _ => return Err(format!("invalid verified expression {op}")),
        };
        Ok(Return::Value(value))
    }

    fn match_value(
        &mut self,
        subject: Value,
        arms: &[Json],
        vector: bool,
        scope: &Bindings,
        depth: usize,
        tail: bool,
    ) -> Answer<Return<'a>> {
        let (tag, fields) = if vector {
            (None, unpack_vector(subject)?)
        } else {
            let Value::Variant(tag, fields) = subject else {
                return Err("match requires a variant".into());
            };
            (Some(tag), fields)
        };
        for arm in arms {
            let [symbol, names, result] = list(arm)? else {
                return Err("invalid verified arm".into());
            };
            if tag
                .as_deref()
                .is_some_and(|tag| symbol.as_str() != Some(tag))
            {
                continue;
            }
            let mut bindings = scope.clone();
            bind_fields(&mut bindings, list(names)?, fields)?;
            return self.eval(result, &bindings, depth, tail);
        }
        Err("no verified match arm selected".into())
    }

    fn parallel(&mut self, lanes: [&[Json]; 2], scope: &Bindings, depth: usize) -> Answer<Value> {
        #[cfg(not(target_family = "wasm"))]
        let isolated = self.isolated_lanes(lanes, scope, depth);
        #[cfg(target_family = "wasm")]
        let isolated: Option<[Value; 2]> = None;
        let group = self.simulation.start_group();
        let mut ready = vec![0, 1];
        let mut steps = [0, 0];
        let mut scopes = isolated.is_none().then(|| [scope.clone(), scope.clone()]);
        let mut results = [None, None];
        while !ready.is_empty() {
            let lane = self.simulation.schedule(group, &ready, &steps);
            let step = steps[lane];
            if let Some(scopes) = &mut scopes {
                let operation = lanes[lane]
                    .get(step)
                    .ok_or("parallel lane did not return")?;
                results[lane] = self.statement(operation, &mut scopes[lane], depth)?;
            }
            steps[lane] += 1;
            if steps[lane] == lanes[lane].len() {
                ready.retain(|candidate| *candidate != lane);
            } else if results[lane].is_some() {
                return Err("parallel lane returned before its final step".into());
            }
        }
        let values = match isolated {
            Some(values) => Vec::from(values),
            None => results
                .into_iter()
                .map(|result| result.ok_or("parallel lane did not return".into()))
                .collect::<Answer<_>>()?,
        };
        Ok(Value::Variant("amber_both".into(), values))
    }
}

pub(super) fn replayed_foreign(
    simulation: &mut Simulation<'_>,
    name: &str,
    arguments: &[Json],
) -> Answer<Option<Value>> {
    simulation
        .replayed_call(name, arguments)?
        .map(|outcome| match outcome {
            Json::Bool(value) => Ok(Value::Bool(value)),
            Json::Number(number) => number
                .to_string()
                .parse()
                .map(Value::Int)
                .map_err(|_| format!("E_FOREIGN_REPLAY: invalid integer result for {name}")),
            _ => Err(format!(
                "E_FOREIGN_REPLAY: invalid recorded result for {name}"
            )),
        })
        .transpose()
}

pub(super) fn fits_abi(arg: &Value, abi: &str, input: bool) -> bool {
    match (arg, abi) {
        (Value::Bool(_), "bool") => true,
        (Value::Int(value), "int") if input => i32::try_from(value).is_ok(),
        (Value::Int(value), "int" | "int64") => i64::try_from(value).is_ok(),
        (Value::Int(value), "uint64") => u64::try_from(value).is_ok(),
        _ => false,
    }
}

fn binary(op: &str, left: Value, right: Value) -> Answer<Value> {
    if matches!(op, "==" | "!=") {
        return Ok(Value::Bool((left == right) == (op == "==")));
    }
    let (left, right): (BigInt, BigInt) = (left.integer()?, right.integer()?);
    Ok(match op {
        "+" => Value::Int(left + right),
        "-" => Value::Int(left - right),
        "*" => Value::Int(left * right),
        "/" | "%" => {
            let (quotient, remainder) = crate::value::euclidean_division(&left, &right)?;
            Value::Int(if op == "/" { quotient } else { remainder })
        }
        "<" => Value::Bool(left < right),
        "<=" => Value::Bool(left <= right),
        ">" => Value::Bool(left > right),
        ">=" => Value::Bool(left >= right),
        _ => return Err(format!("unknown verified operator {op}")),
    })
}

pub(super) fn pack_vector(mut items: Vec<Value>) -> Value {
    let mut tail = Value::Bool(false);
    while let Some(head) = items.pop() {
        tail = Value::Variant("amber_both".into(), vec![head, tail]);
    }
    tail
}

pub(super) fn unpack_vector(mut value: Value) -> Answer<Vec<Value>> {
    let mut items = Vec::new();
    while value != Value::Bool(false) {
        let Value::Variant(tag, fields) = value else {
            return Err("invalid verified vector".into());
        };
        let [item, next] = fields
            .try_into()
            .map_err(|_| "invalid verified vector arity")?;
        if tag != "amber_both" {
            return Err("invalid verified vector constructor".into());
        }
        items.push(item);
        value = next;
    }
    Ok(items)
}

fn bind_fields(bindings: &mut Bindings, names: &[Json], fields: Vec<Value>) -> Answer<()> {
    if names.len() != fields.len() {
        return Err("invalid binding arity".into());
    }
    for (name, field) in names.iter().zip(fields) {
        bindings.insert(string(name)?.into(), field);
    }
    Ok(())
}

fn node(raw: &Json) -> Answer<(&str, &[Json])> {
    let [tag, args @ ..] = list(raw)? else {
        return Err("empty verified node".into());
    };
    Ok((string(tag)?, args))
}

fn list(raw: &Json) -> Answer<&[Json]> {
    raw.as_array()
        .map(Vec::as_slice)
        .ok_or("expected a verified array".into())
}

fn string(raw: &Json) -> Answer<&str> {
    raw.as_str().ok_or("expected a verified name".into())
}
