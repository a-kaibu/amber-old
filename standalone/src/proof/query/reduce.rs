use super::{Expr, Sort, Tokens, division, parse_expression, parse_term, shared, text};
use crate::ir::Answer;
use num_bigint::BigInt;
use num_traits::{Signed, Zero};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;
use std::rc::Rc;

mod axiom;
mod bounds;
mod data;
mod text_access;
mod variant;

const MAX_TERMS: usize = 40_000;
const MAX_SYMBOLIC_CELLS: usize = 64;
pub(super) const TERM_BUDGET: &str = "SMT normalization exceeded its term budget";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Type {
    Scalar(Sort),
    Text,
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
            Expr::Atom("String") => Self::Text,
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
    Data(Rc<variant::Data>),
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Value {
    Scalar(Scalar),
    Text(Scalar),
    Site(String),
    Array(Rc<Array>),
    Data(Rc<variant::Data>),
    Opaque(String, Scalar),
}

impl Value {
    fn kind(&self) -> Type {
        match self {
            Self::Scalar(value) => Type::Scalar(value.sort),
            Self::Text(_) | Self::Site(_) => Type::Text,
            Self::Array(_) => Type::Array,
            Self::Data(_) | Self::Opaque(..) => Type::Other,
        }
    }

    fn shape(&self) -> Answer<Rc<data::Shape>> {
        Ok(match self {
            Self::Scalar(value) => Rc::new(data::Shape::Scalar(value.sort)),
            Self::Text(_) => Rc::new(data::Shape::Text),
            Self::Opaque(kind, _) => Rc::new(data::Shape::Opaque(kind.clone())),
            Self::Data(value) => Rc::clone(&value.shape),
            _ => return Err("a proof constructor field needs a supported value type".into()),
        })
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
            Self::Scalar(value) | Self::Text(value) => Ok(Key::Scalar(value)),
            Self::Site(value) => Ok(Key::Site(value)),
            Self::Data(value) => Ok(Key::Data(value)),
            _ => Err("unsupported symbolic proof argument".into()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Array {
    Origin(String, Vec<Key>),
    Constant(Scalar),
    Store(Rc<Array>, Scalar, Scalar),
    Choice(Scalar, Rc<Array>, Rc<Array>),
}

enum Declaration<'a> {
    Constant(Type, &'a Expr<'a>),
    Function(&'a [Expr<'a>], Type, &'a Expr<'a>),
    Definition(Vec<(&'a str, Type)>, Type, &'a Expr<'a>),
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Group {
    Function(String),
    Array(String),
}

type Scope<'a> = BTreeMap<&'a str, Value>;

#[derive(Default)]
struct SharedValues<'a> {
    values: HashMap<shared::ListId<'a>, Value>,
    bytes: usize,
}

impl<'a> SharedValues<'a> {
    fn remember(&mut self, id: shared::ListId<'a>, value: &Value) {
        const MAX_BYTES: usize = 8 * 1024 * 1024;
        let scalar = match value {
            Value::Scalar(scalar) | Value::Text(scalar) => scalar,
            _ => return,
        };
        let bytes = scalar.code.len() + 128;
        if self.bytes + bytes <= MAX_BYTES {
            self.values.insert(id, value.clone());
            self.bytes += bytes;
        }
    }
}

struct Lowering<'a> {
    declarations: BTreeMap<&'a str, Declaration<'a>>,
    contracts: BTreeMap<&'a str, axiom::Contract<'a>>,
    data: data::Schema<'a>,
    data_bindings: BTreeMap<String, Value>,
    selectors: BTreeMap<String, Vec<Projection>>,
    symbols: BTreeMap<String, Sort>,
    text: text::Model,
    cells: BTreeMap<Group, BTreeMap<Vec<Key>, Value>>,
    divisions: BTreeMap<(String, String), (Scalar, Scalar)>,
    fixed_divisions: Vec<division::FixedCell>,
    dynamic_divisions: Vec<division::Cell>,
    assertions: Vec<Scalar>,
    shared: Option<SharedValues<'a>>,
    fuel: usize,
    bound_depth: usize,
    bound_index: usize,
    conditions: Vec<(Scalar, bool)>,
    compact: bool,
    mode: Mode,
}

pub(super) struct Lowered {
    pub(super) bytes: Vec<u8>,
    pub(super) compact: bool,
    pub(super) text: text::Model,
    pub(super) structured: Model,
    pub(super) fixed_divisions: Vec<division::FixedCell>,
    pub(super) divisions: Vec<division::Cell>,
}

mod model;
pub(super) use model::Model;

#[derive(Clone)]
struct Projection {
    shape: Rc<data::Shape>,
    input: variant::Case,
    result: Value,
}

#[derive(PartialEq, Eq)]
pub(super) enum Mode {
    Plain,
    AliasByteReads,
    Bounds,
    AffineTables,
    BoundedText,
    SharedTerms,
    FusedTables,
    MeasuredRelations,
    Discriminants,
    LengthBounds,
}

impl Mode {
    fn bounded_text(&self) -> bool {
        matches!(
            self,
            Self::BoundedText
                | Self::SharedTerms
                | Self::FusedTables
                | Self::MeasuredRelations
                | Self::Discriminants
                | Self::LengthBounds
        )
    }

    fn piecewise_tables(&self) -> bool {
        *self == Self::AffineTables || self.bounded_text()
    }
}

pub(super) fn lower(input: &[u8], names: &[&str], mode: Mode) -> Answer<Lowered> {
    let text = std::str::from_utf8(input).map_err(|_| "SMT input is not UTF-8")?;
    let mut parser = Tokens { remainder: text }.peekable();
    let mut forms = Vec::new();
    let use_sharing = matches!(
        mode,
        Mode::SharedTerms
            | Mode::FusedTables
            | Mode::MeasuredRelations
            | Mode::Discriminants
            | Mode::LengthBounds
    );
    let mut lists = use_sharing.then(shared::Lists::default);
    while parser.peek().is_some() {
        forms.push(parse_expression(&mut parser, &mut lists)?);
    }
    let mut lowering = Lowering {
        declarations: BTreeMap::new(),
        contracts: BTreeMap::new(),
        data: data::Schema::default(),
        data_bindings: BTreeMap::new(),
        selectors: BTreeMap::new(),
        symbols: BTreeMap::new(),
        text: text::Model::default(),
        cells: BTreeMap::new(),
        divisions: BTreeMap::new(),
        fixed_divisions: Vec::new(),
        dynamic_divisions: Vec::new(),
        assertions: Vec::new(),
        shared: use_sharing.then(SharedValues::default),
        fuel: MAX_TERMS,
        bound_depth: 0,
        bound_index: 0,
        conditions: Vec::new(),
        compact: false,
        mode,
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
    let structured = lowering.requested_model(names)?;
    lowering.render(structured)
}

impl<'a> Lowering<'a> {
    fn form(&mut self, form: &'a Expr<'a>) -> Answer<()> {
        // Declarations and contract registrations can change between forms.
        // Within one form the same closed expression has the same value.
        if let Some(shared) = &mut self.shared {
            shared.values.clear();
            shared.bytes = 0;
        }
        match form.prefix()? {
            ("set-option", [_, _]) => Ok(()),
            ("declare-datatypes", [declarations, bodies]) => self.data.read(declarations, bodies),
            ("declare-sort", [name, Expr::Atom("0")]) => self.data.opaque(name.name()?),
            ("declare-const", [name, layout]) => {
                let name = name.name()?;
                let kind = Type::parse(layout);
                match kind {
                    Type::Scalar(sort) => {
                        self.symbols.insert(name.to_owned(), sort);
                    }
                    Type::Text => {
                        self.symbols.insert(name.to_owned(), Sort::Int);
                        self.text.declare(name);
                    }
                    _ => {}
                }
                self.declare(name, Declaration::Constant(kind, layout))
            }
            ("declare-fun", [name, Expr::List(args), result]) => self.declare(
                name.name()?,
                Declaration::Function(args, Type::parse(result), result),
            ),
            ("define-fun", [name, Expr::List(args), result, body]) => {
                let mut formals = Vec::with_capacity(args.len());
                for argument in args.iter() {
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
                if let Some(contract) = axiom::parse(formula)? {
                    return self.register(contract);
                }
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
        self.fuel = self.fuel.checked_sub(1).ok_or(TERM_BUDGET)?;
        if depth > 192 {
            return Err("SMT normalization exceeded its nesting limit".into());
        }
        Ok(())
    }

    fn term(&mut self, term: &Expr<'a>, scope: &Scope<'a>, depth: usize) -> Answer<Value> {
        self.step(depth)?;
        if let (Some(shared), Expr::List(items)) = (&self.shared, term)
            && scope.is_empty()
            && self.bound_depth == 0
        {
            let id = Rc::as_ptr(items);
            if let Some(value) = shared.values.get(&id) {
                return Ok(value.clone());
            }
            let value = self.expand_term(term, scope, depth)?;
            if let Some(shared) = &mut self.shared {
                shared.remember(id, &value);
            }
            return Ok(value);
        }
        self.expand_term(term, scope, depth)
    }

    fn expand_term(&mut self, term: &Expr<'a>, scope: &Scope<'a>, depth: usize) -> Answer<Value> {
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
                literal if text::is_literal(literal) => {
                    let identity = self.text.literal(literal)?;
                    Ok(Value::Text(Scalar::new(identity.to_string(), Sort::Int)))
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
                    Some(Declaration::Constant(Type::Scalar(sort), _)) => {
                        Ok(Value::Scalar(Scalar::new(name, *sort)))
                    }
                    Some(Declaration::Constant(Type::Text, _)) => {
                        Ok(Value::Text(Scalar::new(name, Sort::Int)))
                    }
                    Some(Declaration::Constant(Type::Array, _)) => Ok(Value::Array(Rc::new(
                        Array::Origin(name.to_owned(), Vec::new()),
                    ))),
                    Some(Declaration::Constant(Type::Other, layout)) => {
                        let shape = self.data.shape(layout)?;
                        self.data_binding(name, &shape, depth + 1)
                    }
                    Some(Declaration::Definition(formals, ..)) if formals.is_empty() => {
                        self.application(name, Vec::new(), depth + 1)
                    }
                    _ if self.data.variant(name).is_some() => {
                        self.construct(name, None, Vec::new())
                    }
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
        let depth = depth + 1;
        if let Expr::List(items) = term {
            match items.as_slice() {
                [Expr::Atom("as"), Expr::Atom(tag), kind] => {
                    return self.construct(tag, Some(kind), Vec::new());
                }
                [Expr::List(head), operands @ ..] => {
                    return self.qualified(head, operands, scope, depth);
                }
                _ => {}
            }
        }
        let (operator, operands) = term.prefix()?;
        if self.bound_depth != 0 {
            if let ("ite", [test, yes, no]) = (operator, operands) {
                let test = self.term(test, scope, depth)?.of_sort(Sort::Bool)?;
                if test.code == "true" {
                    return self.term(yes, scope, depth);
                }
                if test.code == "false" {
                    return self.term(no, scope, depth);
                }
                let yes = self.under_condition(&test, true, yes, scope, depth)?;
                let no = self.under_condition(&test, false, no, scope, depth)?;
                return choice(test, yes, no);
            }
            if let ("=>", [test, consequence]) = (operator, operands) {
                let test = self.term(test, scope, depth)?.of_sort(Sort::Bool)?;
                if test.code == "false" {
                    return Ok(Value::Scalar(variant::boolean("true")));
                }
                let consequence = self.under_condition(&test, true, consequence, scope, depth)?;
                return scalar_operation(
                    "=>",
                    vec![Value::Scalar(test), consequence],
                    Sort::Bool,
                    Sort::Bool,
                );
            }
        }
        if self.mode == Mode::Bounds || self.mode.piecewise_tables() {
            if let Some(value) = bounds::comparison(operator, operands) {
                return Ok(Value::Scalar(Scalar::new(
                    if value { "true" } else { "false" },
                    Sort::Bool,
                )));
            }
            if let ("=>", [path, required]) = (operator, operands) {
                let required = self.term(required, scope, depth)?;
                if matches!(&required, Value::Scalar(value) if value.sort == Sort::Bool && value.code == "true")
                {
                    return Ok(required);
                }
                let path = self.term(path, scope, depth)?;
                return scalar_operation("=>", vec![path, required], Sort::Bool, Sort::Bool);
            }
        }
        if let Some((subject, index)) = text::byte_arguments(term) {
            let Value::Text(subject) = self.term(subject, scope, depth)? else {
                return Err("expected a String operand for byte extraction".into());
            };
            if matches!(self.mode, Mode::FusedTables | Mode::MeasuredRelations)
                && let Some((inner, position)) = text::byte_arguments(index)
                && let Some(table) = self.text.literal_bytes(&subject.code)
            {
                // The inner lookup returns either a byte or -1, so only the
                // first 256 entries can participate in the composition.
                let table = table[..table.len().min(256)].to_vec();
                let Value::Text(inner) = self.term(inner, scope, depth)? else {
                    return Err("expected a String operand for byte extraction".into());
                };
                let position = self.term(position, scope, depth)?.of_sort(Sort::Int)?;
                return self
                    .read_byte(&inner.code, position, depth, Some(&table))
                    .map(Value::Scalar);
            }
            let index = self.term(index, scope, depth)?.of_sort(Sort::Int)?;
            return self
                .text_byte(&subject.code, index, depth)
                .map(Value::Scalar);
        }
        if let Some((subject, first, last)) = text::slice_arguments(term) {
            let Value::Text(subject) = self.term(subject, scope, depth)? else {
                return Err("expected a String operand for slicing".into());
            };
            let first = self.term(first, scope, depth)?.of_sort(Sort::Int)?;
            let last = self.term(last, scope, depth)?.of_sort(Sort::Int)?;
            return self
                .text_slice(&subject.code, first, last, depth)
                .map(Value::Text);
        }
        if let (op @ ("exists" | "forall"), [Expr::List(binders), body]) = (operator, operands) {
            return self.quantifier(op, binders, body, scope, depth);
        }
        if let ("let", [Expr::List(bindings), body]) = (operator, operands) {
            let mut local = BTreeMap::new();
            for binding in bindings.iter() {
                let Expr::List(pair) = binding else {
                    return Err("invalid SMT let binding".into());
                };
                let [name, value] = pair.as_slice() else {
                    return Err("invalid SMT let binding".into());
                };
                if local.insert(name.name()?, self.term(value, scope, depth)?).is_some() {
                    return Err("duplicate SMT let binding".into());
                }
            }
            let mut extended = scope.clone();
            extended.extend(local);
            return self.term(body, &extended, depth);
        }
        if let ("amber_right", [subject]) = (operator, operands)
            && self.data.selector("amber_right").is_some()
        {
            return self.pair_tail(subject, scope, depth);
        }
        if let ("amber_both", [head, tail]) = (operator, operands)
            && self.data.variant("amber_both").is_some()
        {
            return self.pair_term(head, tail, scope, depth);
        }
        if let ("div", [encoded, Expr::Atom("2")]) = (operator, operands)
            && let Ok(("str.len", [value])) = encoded.prefix()
        {
            let Value::Text(value) = self.term(value, scope, depth)? else {
                return Err("expected a String operand for byte length".into());
            };
            return self.text_length(&value.code, depth).map(Value::Scalar);
        }
        if (self.bound_depth != 0 || matches!(self.mode, Mode::Discriminants | Mode::LengthBounds))
            && let (op @ ("=" | "distinct"), [left, right]) = (operator, operands)
        {
            for (subject, constructor) in [(left, right), (right, left)] {
                if let Some(test) = self.reconstruction_test(subject, constructor, scope, depth)? {
                    let value = Value::Scalar(test);
                    return if op == "=" {
                        Ok(value)
                    } else {
                        scalar_operation("not", vec![value], Sort::Bool, Sort::Bool)
                    };
                }
            }
        }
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
            ("div" | "mod", [value, divisor]) => {
                let value = value.clone().of_sort(Sort::Int)?;
                let divisor = divisor.clone().of_sort(Sort::Int)?;
                self.division(operator, value, divisor).map(Value::Scalar)
            }
            ("str.++", [Value::Text(left), Value::Text(right)]) => {
                self.text_concat(left, right, depth).map(Value::Text)
            }
            ("str.len", [Value::Text(value)]) => {
                let length = self.text_length(&value.code, depth)?;
                Ok(Value::Scalar(Scalar::new(
                    format!("(* 2 {})", length.code),
                    Sort::Int,
                )))
            }
            ("and" | "or" | "not" | "=>", _) => {
                scalar_operation(operator, args, Sort::Bool, Sort::Bool)
            }
            ("*", [Value::Scalar(left), Value::Scalar(right)])
                if let Some(product) = self.division_product(left, right) =>
            {
                Ok(Value::Scalar(Scalar::new(product, Sort::Int)))
            }
            ("+" | "-" | "*", _) => scalar_operation(operator, args, Sort::Int, Sort::Int),
            ("<=", [Value::Scalar(zero), Value::Scalar(value)])
            | (">=", [Value::Scalar(value), Value::Scalar(zero)])
                if self.mode == Mode::LengthBounds
                    && zero.sort == Sort::Int
                    && value.sort == Sort::Int
                    && zero.code == "0"
                    && bounds::nonnegative(&parse_term(&value.code)?, &self.text) =>
            {
                Ok(Value::Scalar(variant::boolean("true")))
            }
            ("<" | "<=" | ">" | ">=", _) => scalar_operation(operator, args, Sort::Int, Sort::Bool),
            ("=" | "distinct", [lhs, rhs]) => {
                let equal = if let (Value::Text(left), Value::Text(right)) = (&*lhs, &*rhs) {
                    self.text_equality(left, right, depth)?
                } else if self.mode.bounded_text() {
                    self.bounded_equality(lhs, rhs, depth)?
                } else {
                    equal_values(lhs, rhs)?
                };
                if operator == "=" {
                    Ok(Value::Scalar(equal))
                } else {
                    scalar_operation("not", vec![Value::Scalar(equal)], Sort::Bool, Sort::Bool)
                }
            }
            (tag, _) if self.data.variant(tag).is_some() => self.construct(tag, None, args),
            (selector, [Value::Data(record)]) if self.data.selector(selector).is_some() => {
                self.project_field(selector, record, depth)
            }
            _ => self.application(operator, args, depth),
        }
    }

    fn pair_tail(
        &mut self,
        mut subject: &Expr<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        // Vectors store their elements along a right-associated pair spine.
        // Normalize the subject once and walk that spine without stack growth.
        let mut length = 1;
        while let Ok(("amber_right", [next])) = subject.prefix() {
            self.step(depth)?;
            length += 1;
            subject = next;
        }
        let mut tail = self.term(subject, scope, depth)?;
        for _ in 0..length {
            tail = match tail {
                Value::Data(record) => self.project_field("amber_right", &record, depth)?,
                other => self.application("amber_right", vec![other], depth)?,
            };
        }
        Ok(tail)
    }

    fn pair_term(
        &mut self,
        head: &Expr<'a>,
        mut tail: &Expr<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let mut heads = vec![self.term(head, scope, depth)?];
        while let Ok(("amber_both", [head, rest])) = tail.prefix() {
            self.step(depth)?;
            heads.push(self.term(head, scope, depth)?);
            tail = rest;
        }
        let mut value = self.term(tail, scope, depth)?;
        for head in heads.into_iter().rev() {
            value = self.construct("amber_both", None, vec![head, value])?;
        }
        Ok(value)
    }

    fn reconstruction_test(
        &mut self,
        subject: &Expr<'a>,
        constructor: &Expr<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Option<Scalar>> {
        let Expr::List(parts) = constructor else {
            return Ok(None);
        };
        let [head, field] = parts.as_slice() else {
            return Ok(None);
        };
        let (tag, annotation) = match head {
            Expr::Atom(tag) => (*tag, None),
            Expr::List(parts) => match parts.as_slice() {
                [Expr::Atom("as"), Expr::Atom(tag), sort] => (*tag, Some(sort)),
                _ => return Ok(None),
            },
        };
        let Ok((selector, [selected])) = field.prefix() else {
            return Ok(None);
        };
        if selected != subject
            || self.data.selector(selector) != Some((tag, 0))
            || self
                .data
                .variant(tag)
                .is_none_or(|variant| variant.arity != 1)
        {
            return Ok(None);
        }
        let Value::Data(value) = self.term(subject, scope, depth)? else {
            return Err("expected a datatype in proof reconstruction".into());
        };
        let fields = &field_shape(&value.shape, tag)?.fields;
        if self.data.constructor_shape(tag, annotation, fields)? != value.shape {
            return Err("incompatible proof reconstruction types".into());
        }
        // Rebuilding a constructor from its own field equals the subject
        // exactly when that constructor is active. No field comparison is needed.
        discriminant(&value, tag).map(Some)
    }

    fn bounded_equality(&mut self, left: &Value, right: &Value, depth: usize) -> Answer<Scalar> {
        self.step(depth)?;
        match (left, right) {
            (Value::Text(left), Value::Text(right)) => self.text_equality(left, right, depth),
            (Value::Data(left), Value::Data(right)) if left.shape == right.shape => {
                if Rc::ptr_eq(left, right) {
                    return Ok(variant::boolean("true"));
                }
                variant::equality(left, right, &mut |a, b| {
                    self.bounded_equality(a, b, depth + 1)
                })
            }
            _ => equal_values(left, right),
        }
    }

    fn text_length(&mut self, value: &str, depth: usize) -> Answer<Scalar> {
        self.step(depth)?;
        if let Some(length) = self.text.literal_length(value) {
            return Ok(Scalar::new(length.to_string(), Sort::Int));
        }
        if let Some(view) = text_access::View::parse(value) {
            return self.view_length(&view, depth + 1);
        }
        if let Ok(term) = parse_term(value)
            && let Ok(("ite", [condition, yes, no])) = term.prefix()
        {
            let empty = BTreeMap::new();
            let yes = self.text_length(&yes.instantiate(&empty), depth + 1)?;
            let no = self.text_length(&no.instantiate(&empty), depth + 1)?;
            return Ok(choose_scalar(
                &Scalar::new(condition.instantiate(&empty), Sort::Bool),
                &yes,
                &no,
            ));
        }
        let parts = self.text.parts(value);
        if parts.len() > 1 {
            let parts = parts.into_iter().map(str::to_owned).collect::<Vec<_>>();
            let mut length = self.text_length(&parts[0], depth + 1)?.code;
            for part in &parts[1..] {
                let next = self.text_length(part, depth + 1)?.code;
                length = format!("(+ {length} {next})");
            }
            return Ok(Scalar::new(length, Sort::Int));
        }
        if self.symbols.get(value) != Some(&Sort::Int) {
            return Err("unsupported String length operand in proof".into());
        }
        let length = self
            .text
            .length_symbol(value, || fresh(&mut self.symbols, Sort::Int).code);
        Ok(Scalar::new(length, Sort::Int))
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
            Declaration::Function(formals, result, result_layout) => {
                if args.len() != formals.len()
                    || !formals
                        .iter()
                        .zip(&args)
                        .all(|(declared, value)| Type::parse(declared) == value.kind())
                {
                    return Err(format!("unsupported proof arguments to {name}"));
                }
                for (layout, value) in formals.iter().zip(&args) {
                    if value.kind() == Type::Other
                        && self.data.shape(layout)? != value.shape()?
                    {
                        return Err(format!("mismatched proof argument layout to {name}"));
                    }
                }
                let keys = args
                    .iter()
                    .cloned()
                    .map(Value::key)
                    .collect::<Answer<_>>()?;
                let shape = match *result {
                    Type::Scalar(sort) => Rc::new(data::Shape::Scalar(sort)),
                    Type::Text => Rc::new(data::Shape::Text),
                    Type::Other => self.data.shape(result_layout)?,
                    Type::Array => {
                        return Ok(Value::Array(Rc::new(Array::Origin(name.to_owned(), keys))));
                    }
                };
                let group = Group::Function(name.to_owned());
                let contract = self
                    .contracts
                    .get(name)
                    .filter(|_| {
                        self.cells.get(&group).is_none_or(|cells| !cells.contains_key(&keys))
                    })
                    .cloned();
                let cell = self.application_cell(group, keys, &shape, depth)?;
                if let Some(contract) = contract {
                    self.instantiate_contract(contract, args, &cell, depth)?;
                }
                Ok(cell)
            }
            Declaration::Constant(..) => Err(format!("proof constant {name} is not callable")),
        }
    }

    fn instantiate_contract(
        &mut self,
        contract: axiom::Contract<'a>,
        args: Vec<Value>,
        result: &Value,
        depth: usize,
    ) -> Answer<()> {
        let mut scope = contract
            .binds
            .iter()
            .map(|(name, _)| *name)
            .zip(args)
            .collect::<Scope<'_>>();
        scope.insert(axiom::RESULT, result.clone());
        let relation = self
            .term(&contract.relation, &scope, depth)?
            .of_sort(Sort::Bool)?;
        self.assertions.push(relation);
        Ok(())
    }

    fn register(&mut self, contract: axiom::Contract<'a>) -> Answer<()> {
        let Some(Declaration::Function(params, result, layout)) =
            self.declarations.get(contract.name)
        else {
            return Err("expected a declared function for the proof contract".into());
        };
        if params.len() != contract.binds.len()
            || params
                .iter()
                .zip(&contract.binds)
                .any(|(param, (_, bound))| param != bound)
            || self.contracts.contains_key(contract.name)
            || self
                .cells
                .contains_key(&Group::Function(contract.name.to_owned()))
        {
            return Err(
                "foreign proof contract does not match its unique function declaration".into(),
            );
        }
        if contract.measured() {
            if *result == Type::Array
                || (*result == Type::Other
                    && !matches!(self.data.shape(layout)?.as_ref(), data::Shape::Data { .. }))
            {
                return Err("unsupported measured proof result sort".into());
            }
            // These axioms describe applications in a source-level induction
            // proof. Each concrete relation carries its own decrease guard.
            self.contracts.insert(contract.name, contract);
            return Ok(());
        }
        let Type::Scalar(result) = result else {
            return Err("expected a scalar host function for the proof contract".into());
        };
        let result = *result;
        let mut scope = Scope::new();
        let mut universal = Vec::new();
        for (name, layout) in &contract.binds {
            if let Type::Scalar(sort) = Type::parse(layout) {
                let (binder, value) = self.bind(sort);
                universal.push(binder);
                scope.insert(*name, Value::Scalar(value));
            }
        }
        let (result, value) = self.bind(result);
        scope.insert(axiom::RESULT, Value::Scalar(value));
        // Establish totality for as yet unseen calls as well as the concrete
        // instances. Without this check, finite instantiation preserves only UNSAT.
        self.bound_depth += 1;
        let value = self.term(&contract.relation, &scope, 0);
        self.bound_depth -= 1;
        let relation = value?.of_sort(Sort::Bool)?;
        let witness = format!("(exists ({result}) {})", relation.code);
        let complete = if universal.is_empty() {
            witness
        } else {
            format!("(forall ({}) {witness})", universal.join(" "))
        };
        self.assertions.push(Scalar::new(complete, Sort::Bool));
        self.contracts.insert(contract.name, contract);
        Ok(())
    }

    fn qualified(
        &mut self,
        head: &[Expr<'a>],
        args: &[Expr<'a>],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        match (head, args) {
            ([Expr::Atom("as"), Expr::Atom("const"), kind], [argument])
                if Type::parse(kind) == Type::Array =>
            {
                let value = self.term(argument, scope, depth)?.of_sort(Sort::Int)?;
                Ok(Value::Array(Rc::new(Array::Constant(value))))
            }
            ([Expr::Atom("as"), Expr::Atom(tag), kind], args) => {
                let fields = args
                    .iter()
                    .map(|part| self.term(part, scope, depth))
                    .collect::<Answer<_>>()?;
                self.construct(tag, Some(kind), fields)
            }
            ([Expr::Atom("_"), Expr::Atom("is"), Expr::Atom(tag)], [argument]) => {
                let constructor = self.data.variant(tag).ok_or("unknown proof discriminant")?;
                let family = constructor.family;
                let Value::Data(value) = self.term(argument, scope, depth)? else {
                    return Err("expected a data value in proof discriminant".into());
                };
                if !matches!(value.shape.as_ref(), data::Shape::Data { family: value_kind, .. } if family == value_kind)
                {
                    return Err("incompatible proof discriminant types".into());
                }
                discriminant(&value, tag).map(Value::Scalar)
            }
            _ => Err("unsupported qualified proof application".into()),
        }
    }

    fn quantifier(
        &mut self,
        operator: &str,
        binders: &[Expr<'a>],
        body: &Expr<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let mut nested = scope.clone();
        let mut seen = std::collections::BTreeSet::new();
        let mut output = Vec::new();
        let mut domains = Vec::new();
        for binder in binders {
            let Expr::List(pair) = binder else {
                return Err("invalid proof binder".into());
            };
            let [Expr::Atom(name), type_name] = pair.as_slice() else {
                return Err("invalid proof binder".into());
            };
            if !seen.insert(*name) {
                return Err(format!("duplicate proof binder {name}"));
            }
            let shape = self
                .data
                .shape(type_name)
                .map_err(|_| format!("unsupported quantified sort at {name}"))?;
            let value = self.bind_shape(&shape, &mut output, &mut domains, depth)?;
            nested.insert(*name, value);
        }
        self.bound_depth += 1;
        let value = self.term(body, &nested, depth);
        self.bound_depth -= 1;
        let body = value?.of_sort(Sort::Bool)?;
        if output.is_empty() {
            return Ok(Value::Scalar(body));
        }
        // Flattened tags only represent values of their declared datatype in range.
        let body = if domains.is_empty() {
            body.code
        } else {
            let domain = variant::combine("and", domains)?;
            let connective = if operator == "exists" { "and" } else { "=>" };
            format!("({connective} {} {})", domain.code, body.code)
        };
        let formula = format!("({operator} ({}) {body})", output.join(" "));
        Ok(Value::Scalar(Scalar::new(formula, Sort::Bool)))
    }

    fn bind_shape(
        &mut self,
        shape: &Rc<data::Shape>,
        output: &mut Vec<String>,
        domains: &mut Vec<Scalar>,
        depth: usize,
    ) -> Answer<Value> {
        self.step(depth)?;
        Ok(match shape.as_ref() {
            data::Shape::Scalar(sort) => Value::Scalar(self.bind_scalar(*sort, output)),
            data::Shape::Text => Value::Text(self.bind_scalar(Sort::Int, output)),
            data::Shape::Opaque(name) => return Err(format!("unsupported quantified sort {name}")),
            data::Shape::Data { variants, .. } => {
                let discriminants = match variants.len() {
                    0 => return Err("proof datatype has no constructors".into()),
                    1 => vec![variant::boolean("true")],
                    2 => {
                        let tag = self.bind_scalar(Sort::Bool, output);
                        vec![variant::boolean(format!("(not {})", tag.code)), tag]
                    }
                    count => {
                        let tag = self.bind_scalar(Sort::Int, output).code;
                        domains.push(variant::boolean(format!(
                            "(and (<= 0 {tag}) (< {tag} {count}))"
                        )));
                        (0..count)
                            .map(|case| variant::boolean(format!("(= {tag} {case})")))
                            .collect()
                    }
                };
                let mut cases = Vec::with_capacity(variants.len());
                for (case, active) in variants.iter().zip(discriminants) {
                    let fields = case
                        .fields
                        .iter()
                        .map(|field| self.bind_shape(field, output, domains, depth + 1))
                        .collect::<Answer<_>>()?;
                    cases.push(variant::Case {
                        tag: case.tag.clone(),
                        fields,
                        active,
                    });
                }
                Value::Data(Rc::new(variant::Data {
                    shape: Rc::clone(shape),
                    cases,
                }))
            }
        })
    }

    fn bind_scalar(&mut self, sort: Sort, output: &mut Vec<String>) -> Scalar {
        let (binder, value) = self.bind(sort);
        output.push(binder);
        value
    }

    fn bind(&mut self, sort: Sort) -> (String, Scalar) {
        let symbol = loop {
            let symbol = format!("amber_bound_{}", self.bound_index);
            self.bound_index += 1;
            if !self.declarations.contains_key(symbol.as_str()) {
                break symbol;
            }
        };
        let kind = if sort == Sort::Bool { "Bool" } else { "Int" };
        (format!("({symbol} {kind})"), Scalar::new(symbol, sort))
    }

    fn under_condition(
        &mut self,
        condition: &Scalar,
        expected: bool,
        term: &Expr<'a>,
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        self.conditions.push((condition.clone(), expected));
        let value = self.term(term, scope, depth);
        self.conditions.pop();
        value
    }

    fn construct(
        &mut self,
        tag: &str,
        annotation: Option<&Expr<'_>>,
        fields: Vec<Value>,
    ) -> Answer<Value> {
        let kinds = fields
            .iter()
            .map(Value::shape)
            .collect::<Answer<Vec<_>>>()?;
        let shape = self.data.constructor_shape(tag, annotation, &kinds)?;
        self.compact |=
            matches!(shape.as_ref(), data::Shape::Data { variants, .. } if variants.len() > 1);
        let expected = field_shape(&shape, tag)?;
        if expected.fields != kinds {
            return Err(format!("wrong field type for proof constructor {tag}"));
        }
        Ok(variant::construct(shape, tag, fields))
    }

    fn data_binding(&mut self, name: &str, shape: &Rc<data::Shape>, depth: usize) -> Answer<Value> {
        if let Some(value) = self.data_bindings.get(name) {
            return Ok(value.clone());
        }
        let value = self.extend_shape(shape, depth)?;
        self.data_bindings.insert(name.to_owned(), value.clone());
        Ok(value)
    }

    fn extend_shape(&mut self, shape: &Rc<data::Shape>, depth: usize) -> Answer<Value> {
        self.step(depth)?;
        if shape.pair().is_some() {
            return self.extend_pairs(shape, depth);
        }
        Ok(match shape.as_ref() {
            data::Shape::Scalar(sort) => Value::Scalar(fresh(&mut self.symbols, *sort)),
            data::Shape::Text => Value::Text(fresh(&mut self.symbols, Sort::Int)),
            data::Shape::Opaque(name) => {
                Value::Opaque(name.clone(), fresh(&mut self.symbols, Sort::Int))
            }
            data::Shape::Data { variants, .. } => {
                let discriminants = self.discriminants(variants.len())?;
                let cases = variants
                    .iter()
                    .zip(discriminants)
                    .map(|(case, active)| {
                        let fields = case
                            .fields
                            .iter()
                            .map(|field| self.extend_shape(field, depth + 1))
                            .collect::<Answer<_>>()?;
                        Ok(variant::Case {
                            tag: case.tag.clone(),
                            fields,
                            active,
                        })
                    })
                    .collect::<Answer<_>>()?;
                Value::Data(Rc::new(variant::Data {
                    shape: Rc::clone(shape),
                    cases,
                }))
            }
        })
    }

    fn extend_pairs(&mut self, mut shape: &Rc<data::Shape>, depth: usize) -> Answer<Value> {
        let mut heads = Vec::new();
        while let Some((head, rest)) = shape.pair() {
            if !heads.is_empty() {
                self.step(depth)?;
            }
            heads.push((shape, self.extend_shape(head, depth + 1)?));
            shape = rest;
        }
        let mut tail = self.extend_shape(shape, depth + 1)?;
        for (shape, head) in heads.into_iter().rev() {
            tail = variant::construct(Rc::clone(shape), "amber_both", vec![head, tail]);
        }
        Ok(tail)
    }

    fn discriminants(&mut self, count: usize) -> Answer<Vec<Scalar>> {
        self.compact |= count > 1;
        match count {
            0 => Err("proof datatype has no constructors".into()),
            1 => Ok(vec![variant::boolean("true")]),
            2 => {
                let tag = fresh(&mut self.symbols, Sort::Bool);
                Ok(vec![variant::boolean(format!("(not {})", tag.code)), tag])
            }
            count => {
                let tag = fresh(&mut self.symbols, Sort::Int);
                self.assertions.push(variant::boolean(format!(
                    "(and (<= 0 {}) (< {} {count}))",
                    tag.code, tag.code
                )));
                Ok((0..count)
                    .map(|case| variant::boolean(format!("(= {} {case})", tag.code)))
                    .collect())
            }
        }
    }

    fn project_field(&mut self, name: &str, data: &variant::Data, depth: usize) -> Answer<Value> {
        let (owner, slot) = self
            .data
            .selector(name)
            .ok_or("unregistered proof selector")?;
        let output = field_shape(&data.shape, owner)?
            .fields
            .get(slot)
            .ok_or("missing proof selector shape")?;
        let mut alternatives = Vec::new();
        for alternative in &data.cases {
            if alternative.active.code == "false"
                || self.conditions.iter().rev().any(|(guard, expected)| {
                    excludes_case(&guard.code, *expected, &alternative.active.code)
                })
            {
                continue;
            }
            let value = if alternative.tag == owner {
                alternative
                    .fields
                    .get(slot)
                    .cloned()
                    .ok_or("missing proof selector field")?
            } else {
                self.unspecified_field(name, &data.shape, alternative, output, depth)?
            };
            alternatives.push((alternative.active.clone(), value));
        }
        let mut alternatives = alternatives.into_iter().rev();
        let (_, default) = alternatives
            .next()
            .ok_or("missing cases for proof selector")?;
        alternatives.try_fold(default, |no, (active, yes)| choice(active, yes, no))
    }

    fn unspecified_field(
        &mut self,
        name: &str,
        source: &Rc<data::Shape>,
        input: &variant::Case,
        output: &Rc<data::Shape>,
        depth: usize,
    ) -> Answer<Value> {
        if self.bound_depth != 0 {
            return Err(
                "unconstrained datatype selectors under SMT binders need proof instantiation"
                    .into(),
            );
        }
        // A selector has a total but unspecified value on a different
        // constructor. Keep equal arguments consistent there as well.
        let mut equal_call = Vec::new();
        for previous in self.selectors.get(name).into_iter().flatten() {
            if previous.shape != *source || previous.input.tag != input.tag {
                continue;
            }
            let condition = variant::field_equality(&previous.input, input)?;
            if condition.code == "true" {
                return Ok(previous.result.clone());
            }
            if condition.code != "false" {
                equal_call.push((condition, previous.result.clone()));
            }
        }
        if self
            .selectors
            .get(name)
            .is_some_and(|terms| terms.len() == MAX_SYMBOLIC_CELLS)
        {
            return Err("too many applications of an unspecified proof selector".into());
        }
        let result = self.extend_shape(output, depth + 1)?;
        for (condition, previous) in equal_call {
            let equal = equal_values(&result, &previous)?;
            self.assertions.push(variant::boolean(format!(
                "(=> {} {})",
                condition.code, equal.code
            )));
        }
        self.selectors
            .entry(name.to_owned())
            .or_default()
            .push(Projection {
                shape: Rc::clone(source),
                input: input.clone(),
                result: result.clone(),
            });
        Ok(result)
    }

    fn select(&mut self, array: Rc<Array>, key: Scalar, depth: usize) -> Answer<Scalar> {
        self.step(depth)?;
        match array.as_ref() {
            Array::Origin(name, arguments) => {
                let mut arguments = arguments.clone();
                arguments.push(Key::Scalar(key));
                self.cell(Group::Array(name.clone()), arguments, Sort::Int, depth)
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

    fn cell(
        &mut self,
        group: Group,
        arguments: Vec<Key>,
        sort: Sort,
        depth: usize,
    ) -> Answer<Scalar> {
        self.application_cell(group, arguments, &Rc::new(data::Shape::Scalar(sort)), depth)?
            .scalar()
    }

    fn application_cell(
        &mut self,
        group: Group,
        arguments: Vec<Key>,
        shape: &Rc<data::Shape>,
        depth: usize,
    ) -> Answer<Value> {
        if self.bound_depth != 0 {
            return Err(
                "symbolic function applications under SMT binders need proof instantiation".into(),
            );
        }
        if let Some(cells) = self.cells.get(&group) {
            if let Some(found) = cells.get(&arguments) {
                return Ok(found.clone());
            }
            if cells.len() == MAX_SYMBOLIC_CELLS {
                return Err("too many applications of one symbolic proof function".into());
            }
        }
        let cell = self.extend_shape(shape, depth + 1)?;
        if self.mode == Mode::MeasuredRelations
            && matches!(&group, Group::Function(name) if name.starts_with(axiom::MEASURED))
        {
            // Induction proves a result relation for each call. Separate
            // witnesses for distinct terms overapproximate those results.
            // Exact repetitions still reuse the same cell above.
            self.cells
                .entry(group)
                .or_default()
                .insert(arguments, cell.clone());
            return Ok(cell);
        }
        let cells = self.cells.entry(group).or_default();
        // A finite map extends to a total array or function precisely when
        // applications with equal arguments also have equal results.
        for (previous_args, previous) in cells.iter() {
            let Some(guards) = equivalent_keys(&arguments, previous_args)? else {
                continue;
            };
            let equal = equal_values(&cell, previous)?;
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

    fn division(&mut self, operator: &str, value: Scalar, divisor: Scalar) -> Answer<Scalar> {
        if self.bound_depth != 0 {
            return Err("quantified division requires a wider arithmetic proof theory".into());
        }
        let Some(divisor_value) = constant_integer(&parse_term(&divisor.code)?) else {
            return self.unit_division(operator, value, divisor);
        };
        let divisor = divisor_value;
        if !divisor.is_zero()
            && let Some(dividend) = constant_integer(&parse_term(&value.code)?)
        {
            let (quotient, remainder) = crate::value::euclidean_division(&dividend, &divisor)?;
            let output = if operator == "div" {
                quotient
            } else {
                remainder
            };
            let output = if output.is_negative() {
                format!("(- {})", output.abs())
            } else {
                output.to_string()
            };
            return Ok(Scalar::new(output, Sort::Int));
        }
        let modulus = divisor.abs();
        let magnitude = modulus.to_string();
        let (quotient, remainder) = self
            .divisions
            .entry((value.code, magnitude))
            .or_insert_with_key(|(value, bound)| {
                let quotient = fresh(&mut self.symbols, Sort::Int);
                let remainder = fresh(&mut self.symbols, Sort::Int);
                if divisor.is_zero() {
                    // Safety obligations rule out reaching division by zero.
                    return (quotient, remainder);
                }
                let terms = [
                    format!(
                        "(= {value} (+ (* {bound} {}) {}))",
                        quotient.code, remainder.code
                    ),
                    format!("(<= 0 {})", remainder.code),
                    format!("(< {} {bound})", remainder.code),
                ];
                self.assertions
                    .extend(terms.map(|term| Scalar::new(term, Sort::Bool)));
                self.fixed_divisions.push(division::FixedCell {
                    dividend: value.clone(),
                    modulus,
                    quotient: quotient.code.clone(),
                    remainder: remainder.code.clone(),
                });
                (quotient, remainder)
            });
        match operator {
            "mod" => Ok(remainder.clone()),
            _ if divisor.is_negative() => {
                Ok(Scalar::new(format!("(- {})", quotient.code), Sort::Int))
            }
            _ => Ok(quotient.clone()),
        }
    }

    fn unit_division(&mut self, operator: &str, value: Scalar, divisor: Scalar) -> Answer<Scalar> {
        let d = &divisor.code;
        let dividend = constant_integer(&parse_term(&value.code)?);
        let when_defined = if value == divisor {
            if operator == "div" { "1" } else { "0" }.to_owned()
        } else if dividend.as_ref().is_some_and(BigInt::is_zero) {
            "0".to_owned()
        } else if dividend.as_ref() == Some(&BigInt::from(1)) {
            if operator == "div" {
                format!("(ite (= {d} 1) 1 (ite (= {d} (- 1)) (- 1) 0))")
            } else {
                format!("(ite (or (= {d} 1) (= {d} (- 1))) 0 1)")
            }
        } else if dividend.as_ref() == Some(&BigInt::from(-1)) {
            if operator == "div" {
                format!("(ite (< {d} 0) 1 (- 1))")
            } else {
                format!("(- (ite (< {d} 0) (- {d}) {d}) 1)")
            }
        } else {
            return self.dynamic_division(operator, value, divisor);
        };
        let (quotient, remainder) = self
            .divisions
            .entry((value.code, divisor.code.clone()))
            .or_insert_with(|| {
                (
                    fresh(&mut self.symbols, Sort::Int),
                    fresh(&mut self.symbols, Sort::Int),
                )
            });
        let undefined = if operator == "div" {
            quotient
        } else {
            remainder
        };
        Ok(Scalar::new(
            format!(
                "(ite (= {} 0) {} {when_defined})",
                divisor.code, undefined.code
            ),
            Sort::Int,
        ))
    }

    fn division_product(&self, left: &Scalar, right: &Scalar) -> Option<&str> {
        self.dynamic_divisions.iter().find_map(|cell| {
            ((left.code == cell.quotient && right.code == cell.source.1)
                || (right.code == cell.quotient && left.code == cell.source.1))
                .then_some(cell.product.as_str())
        })
    }

    fn division_operand(&mut self, value: &Scalar) -> Answer<(division::Operand, String)> {
        if let Some(integer) = constant_integer(&parse_term(&value.code)?) {
            return Ok((division::Operand::Constant(integer), value.code.clone()));
        }
        let code = if self.symbols.get(&value.code) == Some(&Sort::Int) {
            value.code.clone()
        } else {
            let name = fresh(&mut self.symbols, Sort::Int).code;
            self.assertions.push(Scalar::new(
                format!("(= {name} {})", value.code),
                Sort::Bool,
            ));
            name
        };
        Ok((division::Operand::Symbol(code.clone()), code))
    }

    fn dynamic_division(
        &mut self,
        operator: &str,
        value: Scalar,
        divisor: Scalar,
    ) -> Answer<Scalar> {
        let source = (value.code.clone(), divisor.code.clone());
        let cell = if let Some(cell) = self
            .dynamic_divisions
            .iter()
            .find(|cell| cell.source == source)
        {
            cell
        } else {
            if self.dynamic_divisions.len() >= MAX_SYMBOLIC_CELLS {
                return Err("too many dynamic divisions in one proof".into());
            }
            let (dividend, a) = self.division_operand(&value)?;
            let (divisor, d) = self.division_operand(&divisor)?;
            let q = fresh(&mut self.symbols, Sort::Int).code;
            let r = fresh(&mut self.symbols, Sort::Int).code;
            let p = fresh(&mut self.symbols, Sort::Int).code;
            // For a nonnegative dividend, the Euclidean quotient and divisor
            // have the same sign (or the quotient is zero), so their product is nonnegative.
            let facts = format!(
                "(ite (= {d} 0) (= {p} 0) (and (= {a} (+ {p} {r})) (<= 0 {r}) \
                   (ite (< 0 {d}) \
                     (and (< {r} {d}) (ite (<= 0 {a}) (and (<= 0 {p}) (<= 0 {q}) (<= {q} {a})) (and (<= {a} {q}) (< {q} 0)))) \
                     (and (< {r} (- {d})) (ite (<= 0 {a}) (and (<= 0 {p}) (<= {q} 0) (<= (- {a}) {q})) (and (< 0 {q}) (<= {q} (- {a}))))))))"
            );
            self.assertions.push(Scalar::new(facts, Sort::Bool));
            self.dynamic_divisions.push(division::Cell {
                source,
                dividend,
                divisor,
                quotient: q,
                remainder: r,
                product: p,
            });
            self.dynamic_divisions.last().expect("inserted division")
        };
        let name = if operator == "div" {
            &cell.quotient
        } else {
            &cell.remainder
        };
        Ok(Scalar::new(name, Sort::Int))
    }

    fn render(mut self, structured: Model) -> Answer<Lowered> {
        if self.text.has_lengths() {
            let used_symbols = self
                .assertions
                .iter()
                .flat_map(|assertion| Tokens {
                    remainder: &assertion.code,
                })
                .collect();
            let constraints = self.text.length_constraints(&used_symbols);
            self.assertions.extend(
                constraints
                    .into_iter()
                    .map(|constraint| Scalar::new(constraint, Sort::Bool)),
            );
        }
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
        Ok(Lowered {
            bytes: text.into_bytes(),
            compact: self.compact,
            text: self.text,
            structured,
            fixed_divisions: self.fixed_divisions,
            divisions: self.dynamic_divisions,
        })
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

fn field_shape<'a>(shape: &'a data::Shape, tag: &str) -> Answer<&'a data::CaseShape> {
    let data::Shape::Data { variants, .. } = shape else {
        return Err("expected a proof datatype shape".into());
    };
    variants
        .iter()
        .find(|variant| variant.tag == tag)
        .ok_or("unknown case of proof datatype".into())
}

fn excludes_case(guard: &str, expected: bool, active: &str) -> bool {
    fn polarity(mut formula: &str, mut positive: bool) -> (&str, bool) {
        while let Some(inner) = formula
            .strip_prefix("(not ")
            .and_then(|inner| inner.strip_suffix(')'))
        {
            formula = inner;
            positive = !positive;
        }
        (formula, positive)
    }

    let (guard, expected) = polarity(guard, expected);
    let (active, positive) = polarity(active, true);
    if guard == active {
        return expected != positive;
    }
    if !(expected && positive && guard.starts_with("(= ") && active.starts_with("(= ")) {
        return false;
    }
    let (Ok(guard), Ok(active)) = (parse_term(guard), parse_term(active)) else {
        return false;
    };
    match (guard.prefix(), active.prefix()) {
        (Ok(("=", [a, Expr::Atom(i)])), Ok(("=", [b, Expr::Atom(j)]))) if a == b => {
            matches!((i.parse::<usize>(), j.parse::<usize>()), (Ok(i), Ok(j)) if i != j)
        }
        _ => false,
    }
}

fn discriminant(value: &variant::Data, tag: &str) -> Answer<Scalar> {
    let active = value
        .cases
        .iter()
        .filter(|case| case.tag == tag)
        .map(|case| case.active.clone())
        .collect();
    variant::combine("or", active)
}

fn equal_values(left: &Value, right: &Value) -> Answer<Scalar> {
    match (left, right) {
        (Value::Scalar(left), Value::Scalar(right)) if left.sort == right.sort => {
            Ok(equality(left, right))
        }
        (Value::Text(left), Value::Text(right)) => Ok(equality(left, right)),
        (Value::Opaque(left_kind, left), Value::Opaque(right_kind, right))
            if left_kind == right_kind =>
        {
            Ok(equality(left, right))
        }
        (Value::Data(left), Value::Data(right)) if left.shape == right.shape => {
            if Rc::ptr_eq(left, right) {
                Ok(variant::boolean("true"))
            } else {
                variant::equality(left, right, &mut equal_values)
            }
        }
        _ => Err("unsupported proof equality operand types".into()),
    }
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
            _ => match equivalent_argument(left, right)?.code.as_str() {
                "true" => {}
                "false" => return Ok(None),
                code => guards.push(code.to_owned()),
            },
        }
    }
    Ok(Some(guards))
}

fn equivalent_argument(left: &Key, right: &Key) -> Answer<Scalar> {
    match (left, right) {
        (Key::Scalar(left), Key::Scalar(right)) => Ok(equality(left, right)),
        (Key::Data(left), Key::Data(right)) if left.shape == right.shape => {
            if left == right {
                Ok(variant::boolean("true"))
            } else {
                variant::equality(left, right, &mut equal_values)
            }
        }
        _ => Err("mismatched proof function argument keys".into()),
    }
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
        (_, Value::Text(yes), Value::Text(no)) => Ok(Value::Text(choose_scalar(&cond, &yes, &no))),
        (_, Value::Array(yes), Value::Array(no)) => {
            Ok(Value::Array(Rc::new(Array::Choice(cond, yes, no))))
        }
        (_, Value::Opaque(kind, yes), Value::Opaque(no_kind, no)) if kind == no_kind => {
            Ok(Value::Opaque(kind, choose_scalar(&cond, &yes, &no)))
        }
        (_, Value::Data(yes), Value::Data(no)) if yes.shape == no.shape => {
            if Rc::ptr_eq(&yes, &no) {
                Ok(Value::Data(yes))
            } else {
                variant::choose(cond, &yes, &no)
            }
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

pub(super) fn constant_integer(term: &Expr<'_>) -> Option<BigInt> {
    if let Expr::Atom(number) = term {
        return number.parse().ok();
    }
    match term.prefix().ok()? {
        ("-", [arg]) => Some(-constant_integer(arg)?),
        ("+", [left, right]) => Some(constant_integer(left)? + constant_integer(right)?),
        ("-", [left, right]) => Some(constant_integer(left)? - constant_integer(right)?),
        ("*", [left, right]) => Some(constant_integer(left)? * constant_integer(right)?),
        _ => None,
    }
}

fn scalar_operation(op: &str, args: Vec<Value>, input: Sort, output: Sort) -> Answer<Value> {
    let mut args = args
        .into_iter()
        .map(|value| value.of_sort(input).map(|scalar| scalar.code))
        .collect::<Answer<Vec<_>>>()?;
    if matches!(op, "and" | "or") {
        let ignored = if op == "and" { "true" } else { "false" };
        args.retain(|argument| argument != ignored);
        if args.is_empty() {
            return Ok(Value::Scalar(Scalar::new(ignored, Sort::Bool)));
        }
        if let [argument] = args.as_slice() {
            return Ok(Value::Scalar(Scalar::new(argument.clone(), Sort::Bool)));
        }
    }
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
