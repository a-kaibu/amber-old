use super::syntax::{Block, Expression, Statement};
use super::trace::{Capability, INITIAL_STORAGE, Terms, Trace, choose, implies};
use super::{Function, Measure, Oracle, Sort, induction, lex};
use crate::ir::Answer;
use crate::proof;
use num_bigint::BigInt;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

mod schedule;
mod variants;
mod vectors;

pub(super) const MAX_FORMULA_BYTES: usize = 1_048_576;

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
    case: Option<String>,
}

impl Binding {
    fn new(value: Value, used: bool) -> Self {
        Self {
            value,
            used: Rc::new(Cell::new(used)),
            case: None,
        }
    }
}

type Scope<'a> = BTreeMap<&'a str, Binding>;

pub(super) fn derive<'a>(
    name: &str,
    oracle: &'a Oracle,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    induction: &'a induction::Induction,
) -> Answer<(Value, induction::Facts)> {
    interpret(name, oracle, bodies, Dialect::Go, None, induction)
        .map(|(value, _, used)| (value, used))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Dialect {
    Amber,
    Go,
}

pub(super) fn derive_trace<'a>(
    name: &str,
    oracle: &'a Oracle,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    dialect: Dialect,
    induction: &'a induction::Induction,
    terms: Terms,
) -> Answer<(Value, Trace, induction::Facts)> {
    let (value, trace, used) = interpret(name, oracle, bodies, dialect, Some(terms), induction)?;
    Ok((value, trace.expect("trace was enabled"), used))
}

fn interpret<'a>(
    name: &str,
    oracle: &'a Oracle,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    dialect: Dialect,
    terms: Option<Terms>,
    induction: &'a induction::Induction,
) -> Answer<(Value, Option<Trace>, induction::Facts)> {
    let mut candidate = Candidate {
        oracle,
        bodies,
        fuel: 100_000,
        dialect,
        trace: None,
        capabilities: &[],
        induction,
        rank: induction.root_measure(oracle, name),
        used: induction::Facts::default(),
    };
    let function = candidate.function(name)?;
    candidate.trace = terms.map(|terms| Trace::new(function.fault_safe.unwrap_or(true), terms));
    let args = function
        .parameters
        .iter()
        .map(|parameter| Value::atom(&parameter.name, parameter.sort.clone()))
        .collect();
    let value = candidate.call(name, args, 0)?;
    Ok((value, candidate.trace, candidate.used))
}

struct Candidate<'a> {
    oracle: &'a Oracle,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    fuel: usize,
    dialect: Dialect,
    trace: Option<Trace>,
    capabilities: &'a [Capability],
    induction: &'a induction::Induction,
    rank: Option<&'a Measure>,
    used: induction::Facts,
}

impl<'a> Candidate<'a> {
    fn function(&self, name: &str) -> Answer<&'a Function> {
        self.oracle
            .functions
            .get(name)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("unsupported call to {name}"))
    }

    fn call(&mut self, name: &str, args: Vec<Value>, depth: usize) -> Answer<Value> {
        if depth > 32 {
            return Err("recursive or deeply nested candidate call".into());
        }
        let function = self.function(name)?;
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
                Binding::new(Value::atom(&arg.term, arg.sort), true),
            );
        }
        if function.effects.contains(&Capability::Storage) {
            let trace = self.trace.as_ref().ok_or("storage calls require a trace")?;
            values.insert(INITIAL_STORAGE.to_owned(), trace.cursor.storage.clone());
        }
        let precondition = proof::instantiate(&function.assumptions, &values)?;
        if depth != 0 && self.induction.contains(name) {
            let measure = function
                .measure
                .as_ref()
                .ok_or("missing induction measure")?;
            let next = proof::instantiate(&measure.value, &values)?;
            let measure_safe = proof::instantiate(&measure.safe, &values)?;
            let mut safe = and(safe, and(precondition.clone(), measure_safe));
            safe = and(safe, format!("(<= 0 {next})"));
            if let Some(rank) = self.rank {
                safe = and(safe, rank.safe.clone());
                safe = and(safe, format!("(< {next} {})", rank.value));
            }
            let arguments = function
                .parameters
                .iter()
                .map(|parameter| values[&parameter.name].as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let term = format!("({} {arguments})", induction::symbol(name));
            if measure.contract != "true" {
                values.insert("a_result".into(), term.clone());
                let contract = proof::instantiate(&measure.contract, &values)?;
                self.used.assume(implies(&precondition, &contract))?;
            }
            self.used.functions.insert(name.to_owned());
            return Value::bounded(term, function.sort.clone(), safe);
        }
        if let Some(guarantee) = &function.foreign_guarantee {
            let arguments = function
                .parameters
                .iter()
                .map(|parameter| values[&parameter.name].clone())
                .collect();
            let trace = self.trace.as_mut().ok_or("foreign calls require a trace")?;
            let term = trace.external(name, &function.sort, arguments)?;
            if self.dialect == Dialect::Amber {
                values.insert("a_result".into(), term.clone());
                let guarantee = proof::instantiate(guarantee, &values)?;
                trace.guarantee(&precondition, &guarantee)?;
            }
            return Value::bounded(term, function.sort.clone(), and(safe, precondition));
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
                        let binding = Binding::new(Value::atom(&value.term, value.sort), false);
                        declared.push((*name, Rc::clone(&binding.used)));
                        scope.insert(name, binding);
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
                Statement::If(Expression::VariantTest(name, kind, _), _, None)
                    if matches!(remaining.last(), Some(Statement::PanicMatch)) =>
                {
                    self.go_match(name, kind, &statements[index..], scope, depth)?
                }
                Statement::If(condition, yes, no) => {
                    let condition = self.expression(condition, &scope, depth)?;
                    if condition.sort != Sort::Bool {
                        return Err("Go if requires a Bool condition".into());
                    }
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
                    let checked = choose(&condition.term, &yes.safe, &no.safe);
                    let term = format!("(ite {} {} {})", condition.term, yes.term, no.term);
                    Value::bounded(term, yes.sort, and(condition.safe, checked))?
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
        let value = match expression {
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
                let term = proof::text_literal(&lex::string_literal(literal)?);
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
                Value::bounded(term, Sort::Bool, and(lhs.safe, implies(&guard, &rhs.safe)))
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
            Expression::Construct(kind, tag, fields) => {
                self.construct(kind, tag, fields, scope, depth)
            }
            Expression::VectorAt([vector, index], abi) => {
                let vector = self.expression(vector, scope, depth)?;
                let index = self.expression(index, scope, depth)?;
                vectors::at(vector, index, abi.as_ref())
            }
            Expression::VectorReplaceAt([vector, index, replacement]) => {
                let vector = self.expression(vector, scope, depth)?;
                let index = self.expression(index, scope, depth)?;
                let replacement = self.expression(replacement, scope, depth)?;
                vectors::replace_at(vector, index, replacement)
            }
            Expression::VectorConcat(kind, [left, right]) => {
                let left = self.expression(left, scope, depth)?;
                let right = self.expression(right, scope, depth)?;
                let sort = self
                    .oracle
                    .types
                    .get(kind)
                    .ok_or("unknown Go concatenation result type")?;
                vectors::concat(left, right, sort)
            }
            Expression::Parallel(kind, lanes) => self.parallel(kind, lanes, scope, depth),
            Expression::VariantTest(name, kind, tag) => {
                self.variant_test(name, kind, tag, scope, depth)
            }
            Expression::VariantField(name, index, sort) => {
                self.variant_field(name, *index, sort, scope)
            }
            Expression::Match(subject, arms) => self.amber_match(subject, arms, scope, depth),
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
                let checked = choose(&condition.term, &yes.safe, &no.safe);
                let term = format!("(ite {} {} {})", condition.term, yes.term, no.term);
                Value::bounded(term, yes.sort, and(condition.safe, checked))
            }
            Expression::Lambda(_) => Err("Go candidate must invoke a closure immediately".into()),
            Expression::Inline(code, expressions) => {
                if expressions.len() != code.parameters.len() {
                    return Err("incorrect Go closure argument count".into());
                }
                let values = self.values(expressions, scope, depth)?;
                let mut inner = if self.dialect == Dialect::Go {
                    scope.clone()
                } else {
                    Scope::new()
                };
                let mut safety = "true".to_owned();
                for ((name, expected), argument) in code.parameters.iter().zip(values) {
                    if expected
                        .as_ref()
                        .is_some_and(|expected| !expected.accepts_go_type(&argument.sort))
                    {
                        return Err("incorrect Go closure argument type".into());
                    }
                    safety = and(safety, argument.safe);
                    inner.insert(
                        name,
                        Binding::new(Value::atom(&argument.term, argument.sort), true),
                    );
                }
                let value = self.block(&code.body, inner, depth + 1)?;
                if code
                    .returns
                    .as_ref()
                    .is_some_and(|sort| !sort.accepts_go_type(&value.sort))
                {
                    return Err("Go inline function result type differs".into());
                }
                Value::bounded(value.term, value.sort, and(safety, value.safe))
            }
        }?;
        self.share_value(value)
    }

    fn share_value(&self, value: Value) -> Answer<Value> {
        let Some(trace) = &self.trace else {
            return Ok(value);
        };
        let term = trace.terms().share(value.sort.smt(), value.term)?;
        let safe = trace.terms().share("Bool", value.safe)?;
        Value::bounded(term, value.sort, safe)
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
    let contents = lex::string_literal(literal)?;
    integer_digits(str::from_utf8(&contents).map_err(|_| "invalid Go integer literal")?)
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
        "Concat" => ("str.++", 2, Sort::String),
        "Length" => ("str.len", 1, Sort::Int),
        "Byte" => ("", 2, Sort::Int),
        "Octet" => ("", 1, Sort::String),
        "Slice" => ("", 3, Sort::String),
        "Sub" => ("-", 2, Sort::Int),
        "Mul" => ("*", 2, Sort::Int),
        "Div" => ("div", 2, Sort::Int),
        "Mod" => ("mod", 2, Sort::Int),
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
        "VariantEqual" if args[0].sort.datatype().is_none() => {
            return Err("Go VariantEqual requires variant operands".into());
        }
        "Equal" if dialect == Dialect::Go && args[0].sort.datatype().is_some() => {
            return Err("Go Equal requires scalar operands".into());
        }
        "Equal" | "VariantEqual" => args[0].sort.clone(),
        "Concat" | "Length" | "Byte" | "Slice" => Sort::String,
        _ => Sort::Int,
    };
    let mut safe = "true".to_owned();
    let mut terms = Vec::with_capacity(arity);
    for (index, arg) in args.into_iter().enumerate() {
        let expected = if matches!(name, "Byte" | "Slice") && index > 0 {
            &Sort::Int
        } else {
            &input
        };
        if &arg.sort != expected {
            return Err(format!("incorrect Go operand type for {name}"));
        }
        terms.push(arg.term);
        safe = and(safe, arg.safe);
    }
    if name == "Byte" {
        return Value::bounded(crate::proof::byte_term(&terms[0], &terms[1]), output, safe);
    }
    if name == "Octet" {
        let value = &terms[0];
        let alphabet = (0..=u8::MAX).collect::<Vec<_>>();
        let alphabet = crate::proof::text_literal(&alphabet);
        let bounds = format!("(and (<= 0 {value}) (< {value} 256))");
        let term = format!("(str.substr {alphabet} (* 2 {value}) (* 2 (- (+ {value} 1) {value})))");
        return Value::bounded(term, output, and(safe, bounds));
    }
    if name == "Slice" {
        let [value, first, last] = terms.as_slice() else {
            return Err("incorrect Go operand count for Slice".into());
        };
        let size = format!("(div (str.len {value}) 2)");
        let bounds = format!("(and (<= 0 {first}) (and (<= {first} {last}) (<= {last} {size})))");
        let term = format!("(str.substr {value} (* 2 {first}) (* 2 (- {last} {first})))");
        return Value::bounded(term, output, and(safe, bounds));
    }
    if matches!(name, "Div" | "Mod") {
        safe = and(safe, format!("(distinct {} 0)", terms[1]));
    }
    let term = format!("({operator} {})", terms.join(" "));
    if name == "Length" {
        return Value::bounded(format!("(div {term} 2)"), output, safe);
    }
    Value::bounded(term, output, safe)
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
