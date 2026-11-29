use super::{Executable, Function, Json, Layout, Module};
use crate::ir::{Answer, Program};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
struct Typed {
    layout: Layout,
    code: Json,
}

type Bindings = Vec<Json>;
type Scope = BTreeMap<String, Typed>;

impl Executable {
    pub fn direct_program(&self) -> Answer<Program> {
        let (entry, _) = self
            .main_function()?
            .ok_or("a verified AOT project needs a public main() -> Bool")?;
        Lower::new(&self.0, entry).program()
    }
}

struct Lower<'a> {
    module: &'a Module,
    entry: &'a str,
    pending: BTreeSet<String>,
    records: BTreeMap<Layout, String>,
    declarations: Vec<Json>,
    counter: usize,
}

impl<'a> Lower<'a> {
    fn new(module: &'a Module, entry: &'a str) -> Self {
        Self {
            module,
            entry,
            pending: BTreeSet::from([entry.to_owned()]),
            records: BTreeMap::new(),
            declarations: Vec::new(),
            counter: 0,
        }
    }

    fn program(mut self) -> Answer<Program> {
        let mut visited = BTreeSet::new();
        while let Some(name) = self.pending.pop_first() {
            if !visited.insert(name.clone()) {
                continue;
            }
            let function = self.function(&name)?;
            let declaration = self
                .declare(&name, function)
                .map_err(|error| format!("E_AOT_LOWER: {name}: {error}"))?;
            self.declarations.push(declaration);
        }
        let module = json!(["amber-ir-v1", "verified", "application", self.declarations]);
        let bytes = serde_json::to_vec(&module).map_err(|error| error.to_string())?;
        Program::read(&bytes)
    }

    fn function(&self, name: &str) -> Answer<&'a Function> {
        self.module
            .functions
            .get(name)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("missing AOT body {name}"))
    }

    fn symbol<'name>(&self, name: &'name str) -> &'name str {
        if self.entry == name { "a_main" } else { name }
    }

    fn declare(&mut self, name: &str, function: &Function) -> Answer<Json> {
        if function.foreign.is_some() || function.scenario.is_some() || !function.effects.is_empty()
        {
            return Err("direct verified builds require pure functions".into());
        }
        let mut scope = Scope::new();
        let mut parameters = Vec::new();
        for parameter in &function.parameters {
            let kind = self.kind(&parameter.layout)?;
            scope.insert(
                parameter.name.clone(),
                typed(&parameter.layout, json!(["get", parameter.name])),
            );
            parameters.push(json!([parameter.name, kind]));
        }
        let (bindings, result) = self.body(&function.body, &mut scope, Some(&function.layout))?;
        let mut body = bindings
            .iter()
            .map(|binding| json!(["let", binding[0], binding[1]]))
            .collect::<Vec<_>>();
        body.push(json!(["return", result.code]));
        Ok(json!([
            "fn",
            self.symbol(name),
            parameters,
            self.kind(&function.layout)?,
            body
        ]))
    }

    fn kind(&mut self, layout: &Layout) -> Answer<String> {
        if let Some(name) = self.records.get(layout) {
            return Ok(name.clone());
        }
        let fields = match layout {
            Layout::Scalar(kind) if matches!(kind.as_str(), "Int" | "Bool") => {
                return Ok(kind.clone());
            }
            Layout::Vector { length, item } => {
                let item = self.kind(item)?;
                (0..*length)
                    .map(|index| json!([index.to_string(), item]))
                    .collect::<Vec<_>>()
            }
            _ => return Err("unsupported layout in a direct verified build".into()),
        };
        let name = format!("AotRecord{}", self.records.len());
        self.records.insert(layout.clone(), name.clone());
        self.declarations.push(json!(["struct", name, fields]));
        Ok(name)
    }

    fn body(
        &mut self,
        statements: &[Json],
        scope: &mut Scope,
        expected: Option<&Layout>,
    ) -> Answer<(Bindings, Typed)> {
        let mut bindings = Vec::new();
        for (index, statement) in statements.iter().enumerate() {
            let [tag, operands @ ..] = array(statement)? else {
                return Err("missing verified statement".into());
            };
            match (tag.as_str(), operands) {
                (Some("return"), [value]) if index + 1 == statements.len() => {
                    let value = self.expression(value, scope, expected)?;
                    return Ok((bindings, value));
                }
                (Some("let"), [name, value]) => {
                    let value = self.expression(value, scope, None)?;
                    scope.insert(string(name)?.into(), self.hold(value, &mut bindings));
                }
                _ => return Err("unsupported statement in a direct verified build".into()),
            }
        }
        Err("verified function body has no return".into())
    }

    fn hold(&mut self, value: Typed, bindings: &mut Bindings) -> Typed {
        let name = format!("aot_local_{}", self.counter);
        self.counter += 1;
        bindings.push(json!([name, value.code]));
        Typed {
            layout: value.layout,
            code: json!(["get", name]),
        }
    }

    fn expression(
        &mut self,
        value: &Json,
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let value = self.node(value, scope, expected)?;
        if expected.is_some_and(|expected| expected != &value.layout) {
            return Err("incompatible layouts in a direct verified expression".into());
        }
        Ok(value)
    }

    fn node(&mut self, value: &Json, scope: &Scope, expected: Option<&Layout>) -> Answer<Typed> {
        if value.is_boolean() {
            return Ok(typed(&bool_layout(), value.clone()));
        }
        let [tag, operands @ ..] = array(value)? else {
            return Err("missing verified expression".into());
        };
        let operator = string(tag)?;
        match (operator, operands) {
            ("var", [name]) => scope
                .get(string(name)?)
                .cloned()
                .ok_or_else(|| "unknown verified variable".into()),
            ("int", [_]) => Ok(typed(&int_layout(), value.clone())),
            ("call", [name, args @ ..]) => self.call(string(name)?, args, scope),
            ("inline", [names, args, body]) => {
                self.inline(array(names)?, array(args)?, array(body)?, scope, expected)
            }
            ("choose", [condition, yes, no]) => {
                let condition = self.expression(condition, scope, Some(&bool_layout()))?;
                let yes = self.expression(yes, scope, expected)?;
                let no = self.expression(no, scope, Some(&yes.layout))?;
                Ok(Typed {
                    layout: yes.layout,
                    code: json!(["choose", condition.code, yes.code, no.code]),
                })
            }
            ("vector", elements) => self.vector(elements, scope, expected),
            ("at", [vector, index]) => self.at(vector, index, scope),
            ("concat", [left, right]) => self.concat(left, right, scope),
            ("match-vector", [subject, arms]) => {
                self.match_vector(subject, array(arms)?, scope, expected)
            }
            ("!" | "-", [inner]) => {
                let layout = if operator == "!" {
                    bool_layout()
                } else {
                    int_layout()
                };
                let inner = self.expression(inner, scope, Some(&layout))?;
                Ok(Typed {
                    layout,
                    code: json!([operator, inner.code]),
                })
            }
            ("+" | "-" | "*" | "<" | "<=" | ">" | ">=" | "&&" | "||", [left, right]) => {
                let booleans = matches!(operator, "&&" | "||");
                let inputs = if booleans {
                    bool_layout()
                } else {
                    int_layout()
                };
                let left = self.expression(left, scope, Some(&inputs))?;
                let right = self.expression(right, scope, Some(&inputs))?;
                let output = if matches!(operator, "+" | "-" | "*") {
                    int_layout()
                } else {
                    bool_layout()
                };
                Ok(Typed {
                    layout: output,
                    code: json!([operator, left.code, right.code]),
                })
            }
            ("==" | "!=", [left, right]) => self.equality(left, right, scope, operator == "!="),
            _ => Err(format!("unsupported direct verified operator {operator}")),
        }
    }

    fn call(&mut self, name: &str, args: &[Json], scope: &Scope) -> Answer<Typed> {
        let function = self.function(name)?;
        if function.parameters.len() != args.len() {
            return Err(format!("incorrect argument count for {name}"));
        }
        self.pending.insert(name.to_owned());
        let mut call = vec![json!("call"), json!(["get", self.symbol(name)])];
        for (value, parameter) in args.iter().zip(&function.parameters) {
            call.push(self.expression(value, scope, Some(&parameter.layout))?.code);
        }
        Ok(typed(&function.layout, Json::Array(call)))
    }

    fn inline(
        &mut self,
        names: &[Json],
        args: &[Json],
        body: &[Json],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        if names.len() != args.len() {
            return Err("incorrect inline argument count".into());
        }
        let mut bindings = Vec::new();
        let mut inner = Scope::new();
        for (name, argument) in names.iter().zip(args) {
            let value = self.expression(argument, scope, None)?;
            inner.insert(string(name)?.into(), self.hold(value, &mut bindings));
        }
        let (body, value) = self.body(body, &mut inner, expected)?;
        bindings.extend(body);
        Ok(with(bindings, value))
    }

    fn vector(
        &mut self,
        elements: &[Json],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let mut item = match expected {
            Some(Layout::Vector { item, .. }) => Some(item.as_ref().clone()),
            _ => None,
        };
        let mut values = Vec::new();
        for element in elements {
            let value = self.expression(element, scope, item.as_ref())?;
            item.get_or_insert(value.layout);
            values.push(value.code);
        }
        let item = item.ok_or("an empty AOT vector needs a known element type")?;
        self.make_vector(item, values)
    }

    fn make_vector(&mut self, item: Layout, values: Vec<Json>) -> Answer<Typed> {
        let layout = Layout::Vector {
            length: values.len(),
            item: Box::new(item),
        };
        let mut record = vec![json!("new"), json!(self.kind(&layout)?)];
        record.extend(values);
        Ok(Typed {
            layout,
            code: Json::Array(record),
        })
    }

    fn at(&mut self, vector: &Json, index: &Json, scope: &Scope) -> Answer<Typed> {
        let vector = self.expression(vector, scope, None)?;
        let index = self.expression(index, scope, Some(&int_layout()))?;
        let (length, item) = vector_layout(&vector.layout)?;
        if length == 0 {
            return Err("cannot lower an index into an empty vector".into());
        }
        let item = item.clone();
        let mut bindings = Vec::new();
        let vector = self.hold(vector, &mut bindings);
        let index = self.hold(index, &mut bindings);
        Ok(with(
            bindings,
            Typed {
                layout: item,
                code: select(&vector.code, &index.code, 0, length),
            },
        ))
    }

    fn concat(&mut self, left: &Json, right: &Json, scope: &Scope) -> Answer<Typed> {
        let left = self.expression(left, scope, None)?;
        let right = self.expression(right, scope, None)?;
        let (left_len, item) = vector_layout(&left.layout)?;
        let (right_len, other) = vector_layout(&right.layout)?;
        if item != other {
            return Err("cannot concatenate AOT vectors with different element layouts".into());
        }
        let item = item.clone();
        let mut bindings = Vec::new();
        let left = self.hold(left, &mut bindings);
        let right = self.hold(right, &mut bindings);
        let values = (0..left_len)
            .map(|index| field(&left.code, index))
            .chain((0..right_len).map(|index| field(&right.code, index)))
            .collect();
        Ok(with(bindings, self.make_vector(item, values)?))
    }

    fn match_vector(
        &mut self,
        subject: &Json,
        arms: &[Json],
        scope: &Scope,
        expected: Option<&Layout>,
    ) -> Answer<Typed> {
        let [arm] = arms else {
            return Err("expected a single verified vector pattern".into());
        };
        let [_, names, body] = array(arm)? else {
            return Err("invalid verified vector pattern".into());
        };
        let subject = self.expression(subject, scope, None)?;
        let (length, item) = vector_layout(&subject.layout)?;
        let names = array(names)?;
        if names.len() != length {
            return Err("incorrect verified vector pattern arity".into());
        }
        let item = item.clone();
        let mut bindings = Vec::new();
        let subject = self.hold(subject, &mut bindings);
        let mut inner = scope.clone();
        for (index, name) in names.iter().enumerate() {
            inner.insert(
                string(name)?.into(),
                typed(&item, field(&subject.code, index)),
            );
        }
        Ok(with(bindings, self.expression(body, &inner, expected)?))
    }

    fn equality(
        &mut self,
        left: &Json,
        right: &Json,
        scope: &Scope,
        negated: bool,
    ) -> Answer<Typed> {
        let left = self.expression(left, scope, None)?;
        let right = self.expression(right, scope, Some(&left.layout))?;
        let mut bindings = Vec::new();
        let left = self.hold(left, &mut bindings);
        let right = self.hold(right, &mut bindings);
        let equals = equal(&left.layout, &left.code, &right.code)?;
        let code = if negated {
            json!(["!", equals])
        } else {
            equals
        };
        Ok(with(bindings, typed(&bool_layout(), code)))
    }
}

fn with(bindings: Bindings, value: Typed) -> Typed {
    if bindings.is_empty() {
        return value;
    }
    Typed {
        layout: value.layout,
        code: json!(["with", bindings, value.code]),
    }
}

fn vector_layout(layout: &Layout) -> Answer<(usize, &Layout)> {
    match layout {
        Layout::Vector { length, item } => Ok((*length, item)),
        _ => Err("expected a verified vector layout".into()),
    }
}

fn field(subject: &Json, index: usize) -> Json {
    json!(["field", subject, index.to_string()])
}

fn select(subject: &Json, index: &Json, begin: usize, end: usize) -> Json {
    if end - begin == 1 {
        return field(subject, begin);
    }
    let middle = begin + (end - begin) / 2;
    json!([
        "choose",
        ["<", index, ["int", middle.to_string()]],
        select(subject, index, begin, middle),
        select(subject, index, middle, end)
    ])
}

fn equal(layout: &Layout, left: &Json, right: &Json) -> Answer<Json> {
    match layout {
        Layout::Scalar(_) => Ok(json!(["==", left, right])),
        Layout::Vector { length, item } => {
            let fields = (0..*length)
                .map(|index| equal(item, &field(left, index), &field(right, index)))
                .collect::<Answer<Vec<_>>>()?;
            Ok(all(&fields))
        }
        _ => Err("unsupported equality in a direct verified build".into()),
    }
}

fn all(expressions: &[Json]) -> Json {
    match expressions {
        [] => Json::Bool(true),
        [one] => one.clone(),
        _ => {
            let (first, second) = expressions.split_at(expressions.len() / 2);
            json!(["&&", all(first), all(second)])
        }
    }
}

fn typed(layout: &Layout, code: Json) -> Typed {
    Typed {
        layout: layout.clone(),
        code,
    }
}

fn bool_layout() -> Layout {
    Layout::Scalar("Bool".into())
}

fn int_layout() -> Layout {
    Layout::Scalar("Int".into())
}

fn array(value: &Json) -> Answer<&[Json]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or("invalid verified expression".into())
}

fn string(value: &Json) -> Answer<&str> {
    value
        .as_str()
        .ok_or("invalid name in verified expression".into())
}
