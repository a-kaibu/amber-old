use super::syntax::{Block, Expression, Statement};
use super::{Function, Sort};
use crate::ir::Answer;
use crate::proof;
use num_bigint::BigInt;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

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
    let mut candidate = Candidate {
        functions,
        bodies,
        fuel: 100_000,
    };
    let function = candidate.function(name)?;
    let args = function
        .parameters
        .iter()
        .map(|parameter| Value::atom(&parameter.name, parameter.sort))
        .collect();
    candidate.call(name, args, 0)
}

struct Candidate<'a> {
    functions: &'a BTreeMap<String, Option<Function>>,
    bodies: &'a BTreeMap<&'a str, Block<'a>>,
    fuel: usize,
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
        let code = self
            .bodies
            .get(name)
            .ok_or_else(|| format!("unsupported body of {name}"))?;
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
        let value = self.block(code, scope, depth)?;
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
                Statement::If(condition, yes, no) => {
                    let condition = self.expression(condition, &scope, depth)?;
                    if let Some(no) = no.as_ref()
                        && !no.is_empty()
                        && !remaining.is_empty()
                    {
                        return Err("unsupported continuation after Go if/else".into());
                    }
                    let yes = self.block(yes, scope.clone(), depth)?;
                    let no = self.block(no.as_deref().unwrap_or(remaining), scope, depth)?;
                    if condition.sort != Sort::Bool || yes.sort != no.sort {
                        return Err("incompatible Go if branches".into());
                    }
                    let checked = format!("(ite {} {} {})", condition.term, yes.safe, no.safe);
                    let term = format!("(ite {} {} {})", condition.term, yes.term, no.term);
                    Value::bounded(term, yes.sort, and(condition.safe, checked))?
                }
            };
            if let Some((name, _)) = declared.iter().find(|(_, used)| !used.get()) {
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
            Expression::Literal(_) => Err("unsupported bare Go string literal".into()),
            Expression::Not(value) => {
                let value = self.expression(value, scope, depth)?;
                if value.sort != Sort::Bool {
                    return Err("Go ! requires a Bool".into());
                }
                Value::bounded(format!("(not {})", value.term), value.sort, value.safe)
            }
            Expression::Logic(operator, lhs, rhs) => {
                let lhs = self.expression(lhs, scope, depth)?;
                let rhs = self.expression(rhs, scope, depth)?;
                if lhs.sort != Sort::Bool || rhs.sort != Sort::Bool {
                    return Err(format!("Go {operator} requires Bool operands"));
                }
                let (smt, guard) = if *operator == "&&" {
                    ("and", lhs.term.clone())
                } else {
                    ("or", format!("(not {})", lhs.term))
                };
                let term = format!("({smt} {} {})", lhs.term, rhs.term);
                Value::bounded(
                    term,
                    Sort::Bool,
                    and(lhs.safe, format!("(=> {guard} {})", rhs.safe)),
                )
            }
            Expression::Call(name, expressions) => {
                if scope.contains_key(name) {
                    return Err(format!("Go call targets a scalar local {name}"));
                }
                let args = self.values(expressions, scope, depth)?;
                self.call(name, args, depth + 1)
            }
            Expression::Intrinsic("Integer", args) => match args.as_slice() {
                [Expression::Literal(literal)] => integer(literal),
                _ => Err("amber.Integer requires one integer string literal".into()),
            },
            Expression::Intrinsic(name, expressions) => {
                intrinsic(name, self.values(expressions, scope, depth)?)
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
    let contents = if let Some(raw) = literal
        .strip_prefix('`')
        .and_then(|text| text.strip_suffix('`'))
    {
        raw.replace('\r', "")
    } else {
        serde_json::from_str::<String>(literal)
            .map_err(|_| "unsupported Go integer string escape")?
    };
    let digits = contents.strip_prefix(['-', '+']).unwrap_or(&contents);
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

fn intrinsic(name: &str, args: Vec<Value>) -> Answer<Value> {
    let (operator, arity, output) = match name {
        "Add" => ("+", 2, Sort::Int),
        "Sub" => ("-", 2, Sort::Int),
        "Mul" => ("*", 2, Sort::Int),
        "Neg" => ("-", 1, Sort::Int),
        "Equal" => ("=", 2, Sort::Bool),
        "Less" => ("<", 2, Sort::Bool),
        "LessEqual" => ("<=", 2, Sort::Bool),
        "Greater" => (">", 2, Sort::Bool),
        "GreaterEqual" => (">=", 2, Sort::Bool),
        _ => return Err(format!("unsupported Go intrinsic {name}")),
    };
    if args.len() != arity {
        return Err(format!("incorrect Go intrinsic arity for {name}"));
    }
    let input = if name == "Equal" {
        args[0].sort
    } else {
        Sort::Int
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
