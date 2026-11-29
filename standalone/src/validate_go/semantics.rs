use super::syntax::{Block, Expression, Statement};
use super::trace::{Capability, Trace};
use super::{Function, Sort};
use crate::ir::Answer;
use crate::proof;
use num_bigint::BigInt;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

mod schedule;

const MAX_FORMULA_BYTES: usize = 1_048_576;

#[derive(Clone)]
pub(super) struct Value {
    pub(super) term: String,
    pub(super) safe: String,
    sort: Sort,
}

impl Value {
    fn atom(term: &str, sort: Sort) -> Self {
        Self {
            term: term.into(),
            safe: "true".into(),
            sort,
        }
    }

    fn bounded(term: String, sort: Sort, safe: String) -> Answer<Self> {
        if term.len().saturating_add(safe.len()) > MAX_FORMULA_BYTES {
            return Err("Go candidate proof formula exceeds the size limit".into());
        }
        Ok(Self { term, safe, sort })
    }
}

#[derive(Clone)]
struct Binding {
    value: Value,
    used: Rc<Cell<bool>>,
}

type Scope<'a> = BTreeMap<&'a str, Binding>;

pub(super) fn derive<'a>(
    name: &str,
    functions: &'a BTreeMap<String, Option<Function>>,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
) -> Answer<Value> {
    interpret(name, functions, bodies, Dialect::Go, None).map(|(value, _)| value)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    Amber,
    Go,
}

pub(super) fn derive_trace<'a>(
    name: &str,
    functions: &'a BTreeMap<String, Option<Function>>,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    dialect: Dialect,
) -> Answer<(Value, Trace)> {
    let (value, trace) = interpret(name, functions, bodies, dialect, Some(Trace::new()))?;
    Ok((value, trace.expect("trace was enabled")))
}

fn interpret<'a>(
    name: &str,
    functions: &'a BTreeMap<String, Option<Function>>,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    dialect: Dialect,
    trace: Option<Trace>,
) -> Answer<(Value, Option<Trace>)> {
    let mut candidate = Candidate {
        functions,
        bodies,
        fuel: 100_000,
        dialect,
        trace,
        capabilities: &[],
    };
    let function = candidate.function(name)?;
    let args = function
        .parameters
        .iter()
        .map(|parameter| Value::atom(&parameter.name, parameter.sort))
        .collect();
    let value = candidate.call(name, args, 0)?;
    Ok((value, candidate.trace))
}

struct Candidate<'a> {
    functions: &'a BTreeMap<String, Option<Function>>,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    fuel: usize,
    dialect: Dialect,
    trace: Option<Trace>,
    capabilities: &'a [Capability],
}

impl<'a> Candidate<'a> {
    fn function(&self, name: &str) -> Answer<&'a Function> {
        self.functions
            .get(name)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("unsupported call to {name}"))
    }

    fn call(&mut self, name: &str, args: Vec<Value>, depth: usize) -> Answer<Value> {
        if depth > 32 {
            return Err("recursive or deeply nested candidate call".into());
        }
        let function = self.function(name)?;
        if function.assumptions.contains("amber_store_initial") {
            return Err(format!(
                "unsupported storage-dependent precondition of {name}"
            ));
        }
        if function.parameters.len() != args.len() {
            return Err(format!("incorrect arguments for {name}"));
        }
        let mut scope = Scope::new();
        let mut values = BTreeMap::new();
        let mut safe = "true".to_owned();
        for (parameter, arg) in function.parameters.iter().zip(args) {
            if arg.sort != parameter.sort {
                return Err(format!("incorrect argument type for {name}"));
            }
            values.insert(parameter.name.clone(), arg.term.clone());
            safe = and(safe, arg.safe);
            scope.insert(
                &parameter.name,
                Binding {
                    value: Value::atom(&arg.term, arg.sort),
                    used: Rc::new(Cell::new(true)),
                },
            );
        }
        let precondition = proof::instantiate(&function.assumptions, &values)?;
        if let Some(guarantee) = &function.foreign_guarantee {
            let arguments = function
                .parameters
                .iter()
                .map(|parameter| values[&parameter.name].clone())
                .collect();
            let trace = self.trace.as_mut().ok_or("foreign calls require a trace")?;
            let term = trace.external(name, function.sort, arguments)?;
            if self.dialect == Dialect::Amber {
                values.insert("a_result".into(), term.clone());
                let guarantee = proof::instantiate(guarantee, &values)?;
                trace.guarantee(&precondition, &guarantee)?;
            }
            return Value::bounded(term, function.sort, and(safe, precondition));
        }
        let code = self
            .bodies
            .get(name)
            .ok_or_else(|| format!("unsupported body of {name}"))?;
        let previous = std::mem::replace(&mut self.capabilities, &function.effects);
        let value = self.block(code, scope, depth)?;
        self.capabilities = previous;
        if value.sort != function.sort {
            return Err(format!("incorrect Go result type for {name}"));
        }
        Value::bounded(
            value.term,
            value.sort,
            and(safe, and(precondition, value.safe)),
        )
    }

    fn block(
        &mut self,
        statements: &[Statement<'a>],
        mut scope: Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let mut declared = Vec::new();
        let mut safe = "true".to_owned();
        for (index, statement) in statements.iter().enumerate() {
            let remaining = &statements[index + 1..];
            let returned = match statement {
                Statement::Bind(name, expression) => {
                    let value = self.expression(expression, &scope, depth)?;
                    safe = and(safe, value.safe);
                    if safe.len() > MAX_FORMULA_BYTES {
                        return Err("Go candidate effects formula exceeds the size limit".into());
                    }
                    if *name != "_" {
                        if scope.contains_key(name) {
                            return Err(format!("unsupported Go local redeclaration of {name}"));
                        }
                        let used = Rc::new(Cell::new(false));
                        declared.push((*name, Rc::clone(&used)));
                        scope.insert(
                            name,
                            Binding {
                                used,
                                value: Value::atom(&value.term, value.sort),
                            },
                        );
                    }
                    continue;
                }
                Statement::Return(expression) => {
                    if !remaining.is_empty() {
                        return Err("unsupported statements after Go return".into());
                    }
                    self.expression(expression, &scope, depth)?
                }
                Statement::PanicMatch => return Err("Go match can reach panic".into()),
                Statement::If(condition, yes, no) => {
                    let condition = self.expression(condition, &scope, depth)?;
                    if condition.sort != Sort::Bool {
                        return Err("Go if requires a Bool condition".into());
                    }
                    if no.is_none() && matches!(remaining, [Statement::PanicMatch]) {
                        if condition.term != "true" || scope.contains_key("panic") {
                            return Err("Go match can reach panic".into());
                        }
                        let matched = self.block(yes, scope, depth)?;
                        Value::bounded(
                            matched.term,
                            matched.sort,
                            and(condition.safe, matched.safe),
                        )?
                    } else {
                        if let Some(no) = no.as_ref()
                            && !no.is_empty()
                            && !remaining.is_empty()
                        {
                            return Err("unsupported continuation after Go if/else".into());
                        }
                        let yes_scope = scope.clone();
                        let no = no.as_deref().unwrap_or(remaining);
                        let (yes, no) = self.branches(
                            &condition.term,
                            |candidate| candidate.block(yes, yes_scope, depth),
                            |candidate| candidate.block(no, scope, depth),
                        )?;
                        if yes.sort != no.sort {
                            return Err("incompatible Go if branches".into());
                        }
                        let checked = format!("(ite {} {} {})", condition.term, yes.safe, no.safe);
                        let term = format!("(ite {} {} {})", condition.term, yes.term, no.term);
                        Value::bounded(term, yes.sort, and(condition.safe, checked))?
                    }
                }
            };
            if self.dialect == Dialect::Go
                && let Some((name, _)) = declared.iter().find(|(_, used)| !used.get())
            {
                return Err(format!("unused Go local {name}"));
            }
            return Value::bounded(returned.term, returned.sort, and(safe, returned.safe));
        }
        Err("candidate Go block has no return".into())
    }

    fn expression(
        &mut self,
        expression: &Expression<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        self.fuel = self
            .fuel
            .checked_sub(1)
            .ok_or("Go candidate proof evaluation exceeded the expression budget")?;
        match expression {
            Expression::Name(name) => {
                if let Some(binding) = scope.get(name) {
                    binding.used.set(true);
                    return Ok(binding.value.clone());
                }
                if matches!(*name, "true" | "false") {
                    return Ok(Value::atom(name, Sort::Bool));
                }
                Err(format!("unknown Go value {name}"))
            }
            Expression::Literal(literal) => {
                let term = proof::text_literal(&string_bytes(literal)?);
                Value::bounded(term, Sort::String, "true".into())
            }
            Expression::Integer(digits) => integer_digits(digits),
            Expression::Not(value) => {
                let value = self.expression(value, scope, depth)?;
                if value.sort != Sort::Bool {
                    return Err("Go ! requires a Bool".into());
                }
                Value::bounded(format!("(not {})", value.term), value.sort, value.safe)
            }
            Expression::Logic(operator, lhs, rhs) => {
                let lhs = self.expression(lhs, scope, depth)?;
                if lhs.sort != Sort::Bool {
                    return Err(format!("Go {operator} requires Bool operands"));
                }
                let (smt, guard) = if *operator == "&&" {
                    ("and", lhs.term.clone())
                } else {
                    ("or", format!("(not {})", lhs.term))
                };
                let (rhs, ()) = self.branches(
                    &guard,
                    |candidate| candidate.expression(rhs, scope, depth),
                    |_| Ok(()),
                )?;
                if rhs.sort != Sort::Bool {
                    return Err(format!("Go {operator} requires Bool operands"));
                }
                let term = format!("({smt} {} {})", lhs.term, rhs.term);
                Value::bounded(
                    term,
                    Sort::Bool,
                    and(lhs.safe, format!("(=> {guard} {})", rhs.safe)),
                )
            }
            Expression::Compare(operator, lhs, rhs) => {
                let lhs = self.expression(lhs, scope, depth)?;
                let rhs = self.expression(rhs, scope, depth)?;
                if !matches!(lhs.sort, Sort::Bool | Sort::String) || lhs.sort != rhs.sort {
                    return Err(format!("Go {operator} requires Bool or String operands"));
                }
                let comparison = if *operator == "==" { "=" } else { "distinct" };
                Value::bounded(
                    format!("({comparison} {} {})", lhs.term, rhs.term),
                    Sort::Bool,
                    and(lhs.safe, rhs.safe),
                )
            }
            Expression::Call(name, expressions) => {
                if scope.contains_key(name) {
                    return Err(format!("Go call targets a scalar local {name}"));
                }
                let mut expressions = expressions.as_slice();
                if self.dialect == Dialect::Go {
                    let effects = &self.function(name)?.effects;
                    if effects.iter().any(|effect| *effect != Capability::Storage) {
                        expressions = self.context_argument(expressions, "amber_sim")?;
                    }
                    if effects.contains(&Capability::Storage) {
                        expressions = self.context_argument(expressions, "amber_storage")?;
                    }
                }
                let args = self.values(expressions, scope, depth)?;
                self.call(name, args, depth + 1)
            }
            Expression::Intrinsic("Integer", args) => match args.as_slice() {
                [Expression::Literal(literal)] => integer(literal),
                _ => Err("amber.Integer requires one integer string literal".into()),
            },
            Expression::Intrinsic(name, expressions) => {
                intrinsic(name, self.values(expressions, scope, depth)?, self.dialect)
            }
            Expression::OptionInt(None) => Ok(Value::atom(super::trace::NONE, Sort::OptionInt)),
            Expression::OptionInt(Some(expression)) => {
                let value = self.expression(expression, scope, depth)?;
                if value.sort != Sort::Int {
                    return Err("Go Option<Int> requires an Int payload".into());
                }
                Value::bounded(
                    format!("(amber_some {})", value.term),
                    Sort::OptionInt,
                    value.safe,
                )
            }
            Expression::Parallel(lanes) => self.parallel(lanes, scope, depth),
            Expression::IsBoolPair(name) => {
                let value = self.expression(&Expression::Name(name), scope, depth)?;
                if value.sort != Sort::PairBool {
                    return Err("Go Bool pair test requires a Bool pair".into());
                }
                Value::bounded("true".into(), Sort::Bool, value.safe)
            }
            Expression::BoolPairField(name, field) => {
                let value = self.expression(&Expression::Name(name), scope, depth)?;
                schedule::pair_field(&value, *field)
            }
            Expression::MatchBoolPair(subject, names, arm) => {
                let value = self.expression(subject, scope, depth)?;
                let mut matched = scope.clone();
                for (field, name) in names.iter().enumerate() {
                    let field = schedule::pair_field(&value, field)?;
                    matched.insert(
                        name,
                        Binding {
                            value: Value::atom(&field.term, field.sort),
                            used: Rc::new(Cell::new(true)),
                        },
                    );
                }
                let result = self.expression(arm, &matched, depth)?;
                Value::bounded(result.term, result.sort, and(value.safe, result.safe))
            }
            Expression::Effect(effect, expressions) => {
                let (arity, sort) = effect.signature();
                if self.trace.is_none() || !self.capabilities.contains(&effect.capability()) {
                    return Err("effect is outside the supported function signature".into());
                }
                let values = self.values(expressions, scope, depth)?;
                if values.len() != arity || values.iter().any(|value| value.sort != Sort::Int) {
                    return Err("incorrect arguments to trace operation".into());
                }
                let mut safe = "true".to_owned();
                let mut arguments = Vec::with_capacity(arity);
                for value in values {
                    safe = and(safe, value.safe);
                    arguments.push(value.term);
                }
                let term = self.trace.as_mut().unwrap().record(*effect, arguments)?;
                Value::bounded(term, sort, safe)
            }
            Expression::Choose(condition, yes, no) => {
                let condition = self.expression(condition, scope, depth)?;
                if condition.sort != Sort::Bool {
                    return Err("Amber condition must be a Bool".into());
                }
                let (yes, no) = self.branches(
                    &condition.term,
                    |candidate| candidate.expression(yes, scope, depth),
                    |candidate| candidate.expression(no, scope, depth),
                )?;
                if yes.sort != no.sort {
                    return Err("incompatible Amber conditional branches".into());
                }
                let checked = format!("(ite {} {} {})", condition.term, yes.safe, no.safe);
                let term = format!("(ite {} {} {})", condition.term, yes.term, no.term);
                Value::bounded(term, yes.sort, and(condition.safe, checked))
            }
            Expression::Inline(sort, body) => {
                let value = self.block(body, scope.clone(), depth)?;
                if value.sort != *sort {
                    return Err("Go inline function result type differs".into());
                }
                Ok(value)
            }
        }
    }

    fn context_argument<'b>(
        &self,
        args: &'b [Expression<'a>],
        name: &str,
    ) -> Answer<&'b [Expression<'a>]> {
        let available = if name == "amber_sim" {
            self.capabilities
                .iter()
                .any(|effect| *effect != Capability::Storage)
        } else {
            self.capabilities.contains(&Capability::Storage)
        };
        match args {
            [Expression::Name(receiver), rest @ ..] if *receiver == name && available => Ok(rest),
            _ => Err(format!("expected current Go context argument {name}")),
        }
    }

    fn branches<Y, N>(
        &mut self,
        condition: &str,
        yes: impl FnOnce(&mut Self) -> Answer<Y>,
        no: impl FnOnce(&mut Self) -> Answer<N>,
    ) -> Answer<(Y, N)> {
        let Some(trace) = &mut self.trace else {
            return Ok((yes(self)?, no(self)?));
        };
        let before = trace.cursor.clone();
        trace.cursor = before.guarded(condition)?;
        let yes_value = yes(self)?;
        let trace = self.trace.as_mut().unwrap();
        let after_yes = std::mem::replace(
            &mut trace.cursor,
            before.guarded(&super::trace::not(condition))?,
        );
        let no_value = no(self)?;
        let trace = self.trace.as_mut().unwrap();
        trace.cursor = before.join(condition, after_yes, trace.cursor.clone())?;
        Ok((yes_value, no_value))
    }

    fn values(
        &mut self,
        expressions: &[Expression<'a>],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Vec<Value>> {
        expressions
            .iter()
            .map(|value| self.expression(value, scope, depth))
            .collect()
    }
}

fn integer(literal: &str) -> Answer<Value> {
    let contents = string_bytes(literal)?;
    integer_digits(str::from_utf8(&contents).map_err(|_| "invalid Go integer literal")?)
}

fn string_bytes(literal: &str) -> Answer<Vec<u8>> {
    if let Some(raw) = literal
        .strip_prefix('`')
        .and_then(|text| text.strip_suffix('`'))
    {
        Ok(raw.bytes().filter(|byte| *byte != b'\r').collect())
    } else {
        crate::text::unquote(literal.as_bytes()).ok_or_else(|| "invalid Go String literal".into())
    }
}

fn integer_digits(contents: &str) -> Answer<Value> {
    let digits = contents.strip_prefix(['-', '+']).unwrap_or(contents);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("invalid Go integer literal".into());
    }
    let number: BigInt = contents.parse().map_err(|_| "invalid Go integer literal")?;
    let term = number.to_string();
    let term = term
        .strip_prefix('-')
        .map(|absolute| format!("(- {absolute})"))
        .unwrap_or(term);
    Value::bounded(term, Sort::Int, "true".into())
}

fn intrinsic(name: &str, args: Vec<Value>, dialect: Dialect) -> Answer<Value> {
    let (operator, arity, output) = match name {
        "Add" => ("+", 2, Sort::Int),
        "Sub" => ("-", 2, Sort::Int),
        "Mul" => ("*", 2, Sort::Int),
        "Neg" => ("-", 1, Sort::Int),
        "Equal" | "VariantEqual" => ("=", 2, Sort::Bool),
        "Less" => ("<", 2, Sort::Bool),
        "LessEqual" => ("<=", 2, Sort::Bool),
        "Greater" => (">", 2, Sort::Bool),
        "GreaterEqual" => (">=", 2, Sort::Bool),
        _ => return Err(format!("unsupported Go intrinsic {name}")),
    };
    if args.len() != arity {
        return Err(format!("incorrect Go intrinsic arity for {name}"));
    }
    let input = match name {
        "VariantEqual" => Sort::OptionInt,
        "Equal"
            if dialect == Dialect::Go
                && matches!(args[0].sort, Sort::OptionInt | Sort::PairBool) =>
        {
            return Err("Go Equal requires scalar operands".into());
        }
        "Equal" => args[0].sort,
        _ => Sort::Int,
    };
    let mut safe = "true".to_owned();
    let mut terms = Vec::with_capacity(arity);
    for arg in args {
        if arg.sort != input {
            return Err(format!("incorrect Go operand type for {name}"));
        }
        terms.push(arg.term);
        safe = and(safe, arg.safe);
    }
    Value::bounded(format!("({operator} {})", terms.join(" ")), output, safe)
}

fn and(left: String, right: String) -> String {
    if left == "true" {
        return right;
    }
    if right == "true" {
        return left;
    }
    format!("(and {left} {right})")
}
