use super::{Expr, Sort, Tokens, expression};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_traits::Signed;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::rc::Rc;

const MAX_TERMS: usize = 40_000;
const MAX_SYMBOLIC_CELLS: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Type {
    Scalar(Sort),
    Site,
    Array,
    Other,
}

impl Type {
    const INT: Self = Self::Scalar(Sort::Int);
    const BOOL: Self = Self::Scalar(Sort::Bool);

    fn parse(expr: &Expr<'_>) -> Self {
        match expr {
            Expr::Atom("Int") => Self::INT,
            Expr::Atom("Bool") => Self::BOOL,
            Expr::Atom("String") => Self::Site,
            Expr::List(parts)
                if matches!(
                    parts.as_slice(),
                    [Expr::Atom("Array"), Expr::Atom("Int"), Expr::Atom("Int")]
                ) =>
            {
                Self::Array
            }
            _ => Self::Other,
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Scalar {
    code: String,
    sort: Sort,
}

impl Scalar {
    fn new(code: impl Into<String>, sort: Sort) -> Self {
        Self {
            code: code.into(),
            sort,
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Scalar(Scalar),
    Site(String),
}

#[derive(Clone)]
enum Value {
    Scalar(Scalar),
    Site(String),
    Array(Rc<Array>),
}

impl Value {
    fn kind(&self) -> Type {
        match self {
            Self::Scalar(value) => Type::Scalar(value.sort),
            Self::Site(_) => Type::Site,
            Self::Array(_) => Type::Array,
        }
    }

    fn scalar(self) -> Answer<Scalar> {
        match self {
            Self::Scalar(value) => Ok(value),
            _ => Err("expected a scalar proof term".into()),
        }
    }

    fn of_sort(self, sort: Sort) -> Answer<Scalar> {
        let value = self.scalar()?;
        if value.sort != sort {
            return Err("mismatched proof operand sort".into());
        }
        Ok(value)
    }

    fn array(self) -> Answer<Rc<Array>> {
        match self {
            Self::Array(array) => Ok(array),
            _ => Err("expected an integer storage array".into()),
        }
    }

    fn key(self) -> Answer<Key> {
        match self {
            Self::Scalar(value) => Ok(Key::Scalar(value)),
            Self::Site(value) => Ok(Key::Site(value)),
            _ => Err("symbolic proof arguments must be scalar".into()),
        }
    }
}

#[derive(Clone)]
enum Array {
    Origin(String, Vec<Key>),
    Constant(Scalar),
    Store(Rc<Array>, Scalar, Scalar),
    Choice(Scalar, Rc<Array>, Rc<Array>),
}

enum Declaration<'a> {
    Constant(Type),
    Function(Vec<Type>, Type),
    Definition(Vec<(&'a str, Type)>, Type, &'a Expr<'a>),
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Function(String),
    Array(String),
}

type Scope<'a> = BTreeMap<&'a str, Value>;

struct Lowering<'a> {
    declarations: BTreeMap<&'a str, Declaration<'a>>,
    symbols: BTreeMap<String, Sort>,
    cells: BTreeMap<Group, BTreeMap<Vec<Key>, Scalar>>,
    remainders: BTreeMap<(String, String), Scalar>,
    assertions: Vec<Scalar>,
    fuel: usize,
}

pub(super) fn lower(input: &[u8]) -> Answer<Vec<u8>> {
    let text = std::str::from_utf8(input).map_err(|_| "SMT input is not UTF-8")?;
    let mut parser = Tokens { remainder: text }.peekable();
    let mut forms = Vec::new();
    while parser.peek().is_some() {
        forms.push(expression(&mut parser, 0)?);
    }
    let mut lowering = Lowering {
        declarations: BTreeMap::new(),
        symbols: BTreeMap::new(),
        cells: BTreeMap::new(),
        remainders: BTreeMap::new(),
        assertions: Vec::new(),
        fuel: MAX_TERMS,
    };
    let Some((last, forms)) = forms.split_last() else {
        return Err("missing SMT commands".into());
    };
    if !matches!(last.prefix()?, ("check-sat", [])) {
        return Err("expected SMT check-sat at end of proof".into());
    }
    for form in forms {
        lowering.form(form)?;
    }
    lowering.render()
}

impl<'a> Lowering<'a> {
    fn form(&mut self, form: &'a Expr<'a>) -> Answer<()> {
        match form.prefix()? {
            ("set-option", [_, _]) | ("declare-datatypes", [_, _]) => Ok(()),
            ("declare-const", [name, kind]) => {
                let name = name.name()?;
                let kind = Type::parse(kind);
                if let Type::Scalar(sort) = kind {
                    self.symbols.insert(name.to_owned(), sort);
                }
                self.declare(name, Declaration::Constant(kind))
            }
            ("declare-fun", [name, Expr::List(args), result]) => self.declare(
                name.name()?,
                Declaration::Function(args.iter().map(Type::parse).collect(), Type::parse(result)),
            ),
            ("define-fun", [name, Expr::List(args), result, body]) => {
                let mut formals = Vec::with_capacity(args.len());
                for argument in args {
                    let Expr::List(pair) = argument else {
                        return Err("invalid SMT formal".into());
                    };
                    let [name, sort] = pair.as_slice() else {
                        return Err("invalid SMT formal binding".into());
                    };
                    let name = name.name()?;
                    if formals.iter().any(|(earlier, _)| *earlier == name) {
                        return Err("duplicate SMT formal".into());
                    }
                    formals.push((name, Type::parse(sort)));
                }
                self.declare(
                    name.name()?,
                    Declaration::Definition(formals, Type::parse(result), body),
                )
            }
            ("assert", [formula]) => {
                let assertion = self.term(formula, &Scope::new(), 0)?.of_sort(Sort::Bool)?;
                self.assertions.push(assertion);
                Ok(())
            }
            (command, _) => Err(format!("unsupported proof command {command}")),
        }
    }

    fn declare(&mut self, name: &'a str, entry: Declaration<'a>) -> Answer<()> {
        if self.declarations.insert(name, entry).is_some() {
            return Err(format!("duplicate proof declaration {name}"));
        }
        Ok(())
    }

    fn step(&mut self, depth: usize) -> Answer<()> {
        self.fuel = self
            .fuel
            .checked_sub(1)
            .ok_or("SMT normalization exceeded its term budget")?;
        if depth > 192 {
            return Err("SMT normalization exceeded its nesting limit".into());
        }
        Ok(())
    }

    fn term(&mut self, term: &Expr<'_>, scope: &Scope<'a>, depth: usize) -> Answer<Value> {
        self.step(depth)?;
        if let Expr::Atom(symbol) = term {
            if let Some(value) = scope.get(symbol) {
                return Ok(value.clone());
            }
            return match *symbol {
                "true" | "false" => Ok(Value::Scalar(Scalar::new(*symbol, Sort::Bool))),
                digits if digits.bytes().all(|byte| byte.is_ascii_digit()) => {
                    Ok(Value::Scalar(Scalar::new(digits, Sort::Int)))
                }
                signed
                    if signed.strip_prefix('-').is_some_and(|text| {
                        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
                    }) =>
                {
                    Ok(Value::Scalar(Scalar::new(
                        format!("(- {})", &signed[1..]),
                        Sort::Int,
                    )))
                }
                site if site
                    .strip_prefix('"')
                    .and_then(|text| text.strip_suffix('"'))
                    .is_some_and(|text| {
                        text.bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"_.$:/-".contains(&byte))
                    }) =>
                {
                    Ok(Value::Site(site.to_owned()))
                }
                name => match self.declarations.get(name) {
                    Some(Declaration::Constant(Type::Scalar(sort))) => {
                        Ok(Value::Scalar(Scalar::new(name, *sort)))
                    }
                    Some(Declaration::Constant(Type::Array)) => Ok(Value::Array(Rc::new(
                        Array::Origin(name.to_owned(), Vec::new()),
                    ))),
                    _ => Err(format!("unsupported proof atom {name}")),
                },
            };
        }
        if let Expr::List(items) = term
            && let [Expr::List(head), argument] = items.as_slice()
            && let [Expr::Atom("as"), Expr::Atom("const"), kind] = head.as_slice()
            && Type::parse(kind) == Type::Array
        {
            let value = self.term(argument, scope, depth + 1)?.of_sort(Sort::Int)?;
            return Ok(Value::Array(Rc::new(Array::Constant(value))));
        }
        let (operator, operands) = term.prefix()?;
        let depth = depth + 1;
        let mut args = operands
            .iter()
            .map(|operand| self.term(operand, scope, depth))
            .collect::<Answer<Vec<_>>>()?;
        match (operator, args.as_mut_slice()) {
            ("ite", [cond, yes, no]) => {
                choice(cond.clone().of_sort(Sort::Bool)?, yes.clone(), no.clone())
            }
            ("select", [array, key]) => {
                let value = self.select(
                    array.clone().array()?,
                    key.clone().of_sort(Sort::Int)?,
                    depth,
                )?;
                Ok(Value::Scalar(value))
            }
            ("store", [array, key, value]) => Ok(Value::Array(Rc::new(Array::Store(
                array.clone().array()?,
                key.clone().of_sort(Sort::Int)?,
                value.clone().of_sort(Sort::Int)?,
            )))),
            ("mod", [value, divisor]) => {
                let value = value.clone().of_sort(Sort::Int)?;
                let divisor = divisor.clone().of_sort(Sort::Int)?;
                self.remainder(value, divisor).map(Value::Scalar)
            }
            ("and" | "or" | "not" | "=>", _) => {
                scalar_operation(operator, args, Sort::Bool, Sort::Bool)
            }
            ("+" | "-" | "*", _) => scalar_operation(operator, args, Sort::Int, Sort::Int),
            ("<" | "<=" | ">" | ">=", _) => scalar_operation(operator, args, Sort::Int, Sort::Bool),
            ("=" | "distinct", [lhs, rhs]) => {
                let lhs = lhs.clone().scalar()?;
                let rhs = rhs.clone().scalar()?;
                if lhs.sort != rhs.sort {
                    return Err("mismatched proof equality operand sorts".into());
                }
                let equal = equality(&lhs, &rhs);
                if operator == "=" {
                    Ok(Value::Scalar(equal))
                } else {
                    scalar_operation("not", vec![Value::Scalar(equal)], Sort::Bool, Sort::Bool)
                }
            }
            _ => self.application(operator, args, depth),
        }
    }

    fn application(&mut self, name: &str, args: Vec<Value>, depth: usize) -> Answer<Value> {
        let entry = self
            .declarations
            .get(name)
            .ok_or_else(|| format!("unsupported proof application {name}"))?;
        match entry {
            Declaration::Definition(formals, sort, body) => {
                if args.len() != formals.len()
                    || !formals
                        .iter()
                        .zip(&args)
                        .all(|((_, declared), value)| *declared == value.kind())
                {
                    return Err(format!("mismatched proof definition arguments of {name}"));
                }
                let scope = formals.iter().map(|(name, _)| *name).zip(args).collect();
                let sort = *sort;
                let value = self.term(body, &scope, depth)?;
                if value.kind() != sort {
                    return Err(format!("mismatched proof definition result of {name}"));
                }
                Ok(value)
            }
            Declaration::Function(formals, result) => {
                if args.len() != formals.len()
                    || !formals
                        .iter()
                        .zip(&args)
                        .all(|(declared, value)| *declared == value.kind())
                {
                    return Err(format!("unsupported proof arguments to {name}"));
                }
                let args = args.into_iter().map(Value::key).collect::<Answer<_>>()?;
                match *result {
                    Type::Scalar(sort) => self
                        .cell(Group::Function(name.to_owned()), args, sort)
                        .map(Value::Scalar),
                    Type::Array => Ok(Value::Array(Rc::new(Array::Origin(name.to_owned(), args)))),
                    _ => Err(format!("unsupported proof result of {name}")),
                }
            }
            Declaration::Constant(_) => Err(format!("proof constant {name} is not callable")),
        }
    }

    fn select(&mut self, array: Rc<Array>, key: Scalar, depth: usize) -> Answer<Scalar> {
        self.step(depth)?;
        match array.as_ref() {
            Array::Origin(name, arguments) => {
                let mut arguments = arguments.clone();
                arguments.push(Key::Scalar(key));
                self.cell(Group::Array(name.clone()), arguments, Sort::Int)
            }
            Array::Constant(value) => Ok(value.clone()),
            Array::Store(base, written_key, value) => {
                // Reading the written cell returns its new value. Other cells
                // retain the value of the base array at the same key.
                let same = equality(written_key, &key);
                if same.code == "true" {
                    return Ok(value.clone());
                }
                let original = self.select(Rc::clone(base), key, depth + 1)?;
                Ok(choose_scalar(&same, value, &original))
            }
            Array::Choice(cond, yes, no) => {
                let yes = self.select(Rc::clone(yes), key.clone(), depth + 1)?;
                let no = self.select(Rc::clone(no), key, depth + 1)?;
                Ok(choose_scalar(cond, &yes, &no))
            }
        }
    }

    fn cell(&mut self, group: Group, arguments: Vec<Key>, sort: Sort) -> Answer<Scalar> {
        let cells = self.cells.entry(group).or_default();
        if let Some(found) = cells.get(&arguments) {
            return Ok(found.clone());
        }
        if cells.len() == MAX_SYMBOLIC_CELLS {
            return Err("too many applications of one symbolic proof function".into());
        }
        let cell = fresh(&mut self.symbols, sort);
        // A finite map extends to a total array or function precisely when
        // applications with equal arguments also have equal results.
        for (previous_args, previous) in cells.iter() {
            let Some(guards) = equivalent_keys(&arguments, previous_args)? else {
                continue;
            };
            let equal = equality(&cell, previous);
            let formula = match guards.as_slice() {
                [] => equal,
                [guard] => Scalar::new(format!("(=> {guard} {})", equal.code), Sort::Bool),
                _ => Scalar::new(
                    format!("(=> (and {}) {})", guards.join(" "), equal.code),
                    Sort::Bool,
                ),
            };
            self.assertions.push(formula);
        }
        cells.insert(arguments, cell.clone());
        Ok(cell)
    }

    fn remainder(&mut self, value: Scalar, divisor: Scalar) -> Answer<Scalar> {
        let divisor = divisor
            .code
            .parse::<BigInt>()
            .ok()
            .filter(BigInt::is_positive)
            .ok_or("proof mod requires a positive constant modulus")?
            .to_string();
        if let Some(remainder) = self.remainders.get(&(value.code.clone(), divisor.clone())) {
            return Ok(remainder.clone());
        }
        let quotient = fresh(&mut self.symbols, Sort::Int);
        let remainder = fresh(&mut self.symbols, Sort::Int);
        // A positive divisor gives a unique Euclidean remainder.
        let terms = [
            format!(
                "(= {} (+ (* {divisor} {}) {}))",
                value.code, quotient.code, remainder.code
            ),
            format!("(<= 0 {})", remainder.code),
            format!("(< {} {divisor})", remainder.code),
        ];
        self.assertions
            .extend(terms.map(|term| Scalar::new(term, Sort::Bool)));
        self.remainders
            .insert((value.code, divisor), remainder.clone());
        Ok(remainder)
    }

    fn render(self) -> Answer<Vec<u8>> {
        let mut text = String::new();
        for (symbol, sort) in self.symbols {
            let sort = if sort == Sort::Bool { "Bool" } else { "Int" };
            writeln!(text, "(declare-const {symbol} {sort})").map_err(|error| error.to_string())?;
        }
        for assertion in self.assertions {
            writeln!(text, "(assert {})", assertion.code).map_err(|error| error.to_string())?;
            if text.len() > 2_000_000 {
                return Err("normalized proof exceeds its size limit".into());
            }
        }
        text.push_str("(check-sat)\n");
        Ok(text.into_bytes())
    }
}

fn fresh(symbols: &mut BTreeMap<String, Sort>, sort: Sort) -> Scalar {
    let mut name = format!("amber_cell_{}", symbols.len());
    while symbols.contains_key(&name) {
        name.push('_');
    }
    symbols.insert(name.clone(), sort);
    Scalar::new(name, sort)
}

fn equivalent_keys(left: &[Key], right: &[Key]) -> Answer<Option<Vec<String>>> {
    let mut guards = Vec::new();
    for (left, right) in left.iter().zip(right) {
        match (left, right) {
            (Key::Site(a), Key::Site(b)) => {
                if a != b {
                    return Ok(None);
                }
            }
            (Key::Scalar(a), Key::Scalar(b)) => {
                let comparison = equality(a, b);
                match comparison.code.as_str() {
                    "true" => {}
                    "false" => return Ok(None),
                    _ => guards.push(comparison.code),
                }
            }
            _ => return Err("mismatched proof function argument keys".into()),
        }
    }
    Ok(Some(guards))
}

fn equality(left: &Scalar, right: &Scalar) -> Scalar {
    let code = if left.code == right.code {
        "true".to_owned()
    } else if left.sort == Sort::Bool
        && matches!(left.code.as_str(), "true" | "false")
        && matches!(right.code.as_str(), "true" | "false")
    {
        "false".to_owned()
    } else {
        format!("(= {} {})", left.code, right.code)
    };
    Scalar::new(code, Sort::Bool)
}

fn choice(cond: Scalar, yes: Value, no: Value) -> Answer<Value> {
    if yes.kind() != no.kind() {
        return Err("incompatible proof branches".into());
    }
    match (cond.code.as_str(), yes, no) {
        ("true", yes, _) => Ok(yes),
        ("false", _, no) => Ok(no),
        (_, Value::Scalar(yes), Value::Scalar(no)) => {
            Ok(Value::Scalar(choose_scalar(&cond, &yes, &no)))
        }
        (_, Value::Array(yes), Value::Array(no)) => {
            Ok(Value::Array(Rc::new(Array::Choice(cond, yes, no))))
        }
        _ => Err("unsupported symbolic proof choice".into()),
    }
}

fn choose_scalar(cond: &Scalar, yes: &Scalar, no: &Scalar) -> Scalar {
    if cond.code == "true" || yes == no {
        return yes.clone();
    }
    if cond.code == "false" {
        return no.clone();
    }
    Scalar::new(
        format!("(ite {} {} {})", cond.code, yes.code, no.code),
        yes.sort,
    )
}

fn scalar_operation(op: &str, args: Vec<Value>, input: Sort, output: Sort) -> Answer<Value> {
    let args = args
        .into_iter()
        .map(|value| value.of_sort(input).map(|scalar| scalar.code))
        .collect::<Answer<Vec<_>>>()?;
    let code = match (op, args.as_slice()) {
        ("not", [value]) if value == "true" => "false".to_owned(),
        ("not", [value]) if value == "false" => "true".to_owned(),
        ("and" | "or", args)
            if args
                .iter()
                .any(|value| value == if op == "and" { "false" } else { "true" }) =>
        {
            if op == "and" {
                "false".to_owned()
            } else {
                "true".to_owned()
            }
        }
        _ => format!("({op} {})", args.join(" ")),
    };
    if code.len() > 1_000_000 {
        return Err("normalized SMT term exceeds its size limit".into());
    }
    Ok(Value::Scalar(Scalar::new(code, output)))
}
