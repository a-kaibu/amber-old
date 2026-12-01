use super::query::{Expr, parse_term};
use crate::ir::{Answer, Program};
#[cfg(feature = "compiler-runtime")]
pub(crate) use command_runtime::{LinkedCompiler, call_linked_compiler, linked_compiler};
use num_bigint::BigInt;
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

#[cfg(any(feature = "command-runtime", feature = "compiler-runtime"))]
mod command_runtime;
mod direct;
mod plan;
mod simulation;
mod tests;
#[cfg(feature = "command-runtime")]
pub(crate) use command_runtime::run as run_aot_command;
#[cfg(all(
    feature = "command-runtime",
    feature = "browser",
    target_os = "unknown"
))]
pub(crate) use command_runtime::run_browser as run_browser_command;
pub(crate) use direct::{FixedEntry, STATUS_COMMAND, VerifiedApplication, VerifiedCommand};
pub use simulation::{Clock, EffectSources, FaultPlan, Random, Recording, Storage};
pub use tests::{TestRecording, TestReport};

#[derive(Clone, PartialEq, Eq)]
enum Value {
    Int(BigInt),
    Bool(bool),
    Text(Arc<[u8]>),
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

    fn byte_length(self) -> Answer<BigInt> {
        match self {
            Self::Text(bytes) => Ok(BigInt::from(bytes.len())),
            _ => Err("expected a String expression".into()),
        }
    }

    fn byte_at(self, index: BigInt) -> Answer<BigInt> {
        let Self::Text(bytes) = self else {
            return Err("expected a String expression".into());
        };
        let byte = usize::try_from(&index)
            .ok()
            .and_then(|index| bytes.get(index));
        Ok(byte.map_or_else(|| BigInt::from(-1), |byte| BigInt::from(*byte)))
    }

    fn byte_slice(self, first: BigInt, last: BigInt, clamp: bool) -> Answer<Self> {
        let Self::Text(bytes) = self else {
            return Err("expected a String expression".into());
        };
        let start = usize::try_from(&first);
        if clamp {
            let Ok(start) = start else {
                return Ok(Self::Text([].into()));
            };
            if last <= first || start >= bytes.len() {
                return Ok(Self::Text([].into()));
            }
            let end = usize::try_from(&last)
                .unwrap_or(bytes.len())
                .min(bytes.len());
            return Ok(Self::Text(bytes[start..end].into()));
        }
        let interval = start.ok().zip(usize::try_from(&last).ok());
        let selected = interval
            .and_then(|(start, end)| bytes.get(start..end))
            .ok_or("E_BOUNDS: String slice is outside the byte range")?;
        Ok(Self::Text(selected.into()))
    }

    fn concatenate(self, right: Self) -> Answer<Self> {
        let (Self::Text(left), Self::Text(right)) = (self, right) else {
            return Err("String concatenation requires two String values".into());
        };
        let mut bytes = Vec::with_capacity(left.len() + right.len());
        bytes.extend_from_slice(&left);
        bytes.extend_from_slice(&right);
        Ok(Self::Text(bytes.into()))
    }
}

#[derive(Deserialize)]
struct Module {
    functions: BTreeMap<String, Option<Function>>,
    #[serde(default)]
    tests: Vec<tests::Target>,
}

#[derive(Deserialize, Serialize)]
struct Function {
    label: Option<String>,
    trace_name: Option<String>,
    scenario: Option<Scenario>,
    parameters: Vec<Parameter>,
    layout: Layout,
    domain: String,
    requires: Json,
    #[serde(default)]
    body: Vec<Json>,
    #[serde(default)]
    effects: Vec<String>,
    fault_safe: Option<bool>,
    foreign: Option<Foreign>,
}

#[derive(Deserialize, Serialize)]
struct Scenario {
    seeds: u64,
    faults: Json,
}

#[derive(Deserialize, Serialize)]
struct Foreign {
    module: String,
    symbol: String,
    inputs: Vec<String>,
    output: String,
    domain: String,
    ensures: Json,
    provider: Option<String>,
}

impl Foreign {
    fn portable_entry(&self) -> Answer<Option<&'static str>> {
        let entry = crate::portable_host::math_bits(&self.module, &self.symbol);
        if entry.is_some()
            && (!matches!(self.inputs.as_slice(), [kind] if kind == "uint64")
                || self.output != "int")
        {
            return Err(format!(
                "E_FOREIGN_ABI: {}.{} expects (uint64) -> int",
                self.module, self.symbol
            ));
        }
        Ok(entry)
    }
}

#[derive(Deserialize, Serialize)]
struct Parameter {
    name: String,
    layout: Layout,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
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

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
struct Constructor {
    symbol: String,
    fields: Vec<Layout>,
}

pub struct Run<'a> {
    pub args: Vec<Json>,
    pub seed: u32,
    pub faults: FaultPlan,
    pub replay: Option<&'a Recording>,
    pub sources: EffectSources<'a>,
    pub trace: bool,
}

pub struct Executable(Module);

#[derive(Serialize)]
pub struct Sweep {
    pub ok: bool,
    tested: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_failure: Option<Recording>,
}

#[derive(Serialize)]
pub struct ScenarioResults {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed: Option<String>,
    pub scenarios: BTreeMap<String, Sweep>,
}

impl Executable {
    pub fn load(program: &Program, source: &[u8]) -> Answer<Self> {
        let bytes = Self::emit(program, source, None)?;
        Self::read(&bytes)
    }

    pub fn read(bytes: &[u8]) -> Answer<Self> {
        let module: Module = serde_json::from_slice(bytes)
            .map_err(|error| format!("invalid verified module: {error}"))?;
        for function in module.functions.values().flatten() {
            let Some(foreign) = &function.foreign else {
                continue;
            };
            foreign.portable_entry()?;
            if let Some(name) = &foreign.provider {
                let provider = module
                    .functions
                    .get(name)
                    .and_then(Option::as_ref)
                    .ok_or_else(|| {
                        format!("E_FOREIGN_PROVIDER: missing verified implementation {name}")
                    })?;
                if provider.foreign.is_some()
                    || provider.scenario.is_some()
                    || !provider.effects.is_empty()
                    || provider.parameters.len() != function.parameters.len()
                    || provider
                        .parameters
                        .iter()
                        .zip(&function.parameters)
                        .any(|(a, b)| a.layout != b.layout)
                    || provider.layout != function.layout
                {
                    return Err(format!(
                        "E_FOREIGN_PROVIDER: incompatible verified implementation {name}"
                    ));
                }
            }
        }
        Ok(Self(module))
    }

    fn main_function(&self) -> Answer<Option<(&str, &Function)>> {
        let mut entries = self.0.functions.iter().filter_map(|(name, function)| {
            let function = function.as_ref()?;
            let label = function.label.as_deref()?;
            (label == "main" || label.ends_with(".main")).then_some((name.as_str(), function))
        });
        let first = entries.next();
        if entries.next().is_some() {
            return Err("multiple public main functions in verified project".into());
        }
        Ok(first)
    }

    pub fn status_entry(&self) -> Option<&str> {
        self.main_function()
            .ok()
            .flatten()
            .and_then(|(_, function)| {
                if function.parameters.is_empty()
                    && matches!(&function.layout, Layout::Scalar(kind) if kind == "Bool")
                {
                    function.label.as_deref()
                } else {
                    None
                }
            })
    }

    pub fn emit(program: &Program, source: &[u8], cache: Option<&Path>) -> Answer<Vec<u8>> {
        super::with_cache(cache, |solver| {
            program.text_entry("a_verified_scalar_module", &[source, b"portable"], solver)
        })
    }

    pub fn emit_project(program: &Program, source: &[u8], cache: Option<&Path>) -> Answer<Vec<u8>> {
        #[cfg(not(target_family = "wasm"))]
        if let Some(modules) = super::project_build::emit(program, source, cache)? {
            return Ok(modules);
        }
        Self::emit(program, source, cache)
    }

    pub fn load_tests(
        program: &Program,
        source: &[u8],
        selection: &str,
        cache: Option<&Path>,
    ) -> Answer<Self> {
        let bytes = super::with_cache(cache, |solver| {
            program.text_entry(
                "a_verified_test_module",
                &[source, selection.as_bytes()],
                solver,
            )
        })?;
        Self::read(&bytes)
    }

    fn entry(&self, name: &str) -> Answer<&Function> {
        self.0
            .functions
            .values()
            .filter_map(Option::as_ref)
            .find(|function| function.label.as_deref() == Some(name))
            .ok_or_else(|| format!("unknown or unsupported entry {name}"))
    }

    pub fn run(&self, name: &str, run: Run<'_>) -> Answer<Recording> {
        self.execute(self.entry(name)?, run)
    }

    pub fn run_with_storage(
        &self,
        name: &str,
        run: Run<'_>,
        storage: Storage,
    ) -> Answer<(Recording, Storage)> {
        self.execute_inner(self.entry(name)?, run, None, storage)
    }

    pub fn sweep(
        &self,
        name: &str,
        args: &[Json],
        start: u64,
        count: u64,
        faults: &FaultPlan,
    ) -> Answer<Sweep> {
        self.sweep_entry(self.entry(name)?, args, start, count, faults)
    }

    fn sweep_entry(
        &self,
        function: &Function,
        args: &[Json],
        start: u64,
        count: u64,
        faults: &FaultPlan,
    ) -> Answer<Sweep> {
        if !matches!(&function.layout, Layout::Scalar(kind) if kind == "Bool") {
            return Err(
                "E_INPUT: a sweep scenario must be a runnable function returning Bool".into(),
            );
        }
        let end = start
            .checked_add(count)
            .filter(|end| count > 0 && *end <= (1u64 << 32))
            .ok_or(
                "E_INPUT: sweep seed range must be nonempty and stay within unsigned 32-bit values",
            )?;
        for seed in start..end {
            let recording = self.execute(
                function,
                Run {
                    args: args.to_vec(),
                    seed: seed as u32,
                    faults: faults.clone(),
                    replay: None,
                    sources: EffectSources::default(),
                    trace: true,
                },
            )?;
            if !recording.passed() {
                return Ok(Sweep {
                    ok: false,
                    tested: seed - start + 1,
                    first_failure: Some(recording),
                });
            }
        }
        Ok(Sweep {
            ok: true,
            tested: count,
            first_failure: None,
        })
    }

    pub fn simulate(&self, name: &str) -> Answer<Sweep> {
        let function = self.entry(name)?;
        let scenario = function
            .scenario
            .as_ref()
            .ok_or_else(|| format!("E_SIMULATION: unknown simulation {name}"))?;
        self.sweep_entry(
            function,
            &[],
            0,
            scenario.seeds,
            &FaultPlan::parse(scenario.faults.clone())?,
        )
    }

    pub fn simulations(&self) -> Answer<ScenarioResults> {
        let scenarios = self
            .0
            .functions
            .values()
            .filter_map(Option::as_ref)
            .filter(|function| function.scenario.is_some())
            .filter_map(|function| function.label.as_deref())
            .collect::<std::collections::BTreeSet<_>>();
        let mut report = ScenarioResults {
            ok: true,
            failed: None,
            scenarios: BTreeMap::new(),
        };
        for name in scenarios {
            let result = self.simulate(name)?;
            report.ok = result.ok;
            report.scenarios.insert(name.to_owned(), result);
            if !report.ok {
                report.failed = Some(name.to_owned());
                break;
            }
        }
        Ok(report)
    }

    fn execute(&self, function: &Function, run: Run<'_>) -> Answer<Recording> {
        self.execute_inner(function, run, None, Storage::default())
            .map(|(recording, _)| recording)
    }

    fn execute_inner(
        &self,
        function: &Function,
        run: Run<'_>,
        foreign: Option<&[simulation::Event]>,
        storage: Storage,
    ) -> Answer<(Recording, Storage)> {
        if run.args.len() != function.parameters.len() {
            return Err(format!(
                "expected {} arguments, got {}",
                function.parameters.len(),
                run.args.len()
            ));
        }
        if function.fault_safe == Some(false) && !run.faults.write.is_empty() {
            return Err("E_FAULT_CONTRACT: storage write failures could violate a contract or call precondition".into());
        }
        let args = run
            .args
            .into_iter()
            .zip(&function.parameters)
            .enumerate()
            .map(|(index, (argument, param))| {
                decode(argument, &param.layout)
                    .map_err(|error| format!("argument {}: {error}", index + 1))
            })
            .collect::<Answer<_>>()?;
        let mut simulation = simulation::Simulation::new(
            run.seed,
            run.faults,
            run.replay,
            foreign,
            storage,
            run.sources,
            run.trace,
        )?;
        let value = plan::Interpreter::new(&self.0, &mut simulation).invoke(function, args, 0)?;
        simulation.finish(run.seed, encode(value, &function.layout)?)
    }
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
            (value, "String") => Ok(Value::Text(crate::text::from_json(value)?.into())),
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
        (Value::Text(value), Layout::Scalar(sort)) if sort == "String" => {
            Ok(crate::text::to_json(&value))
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

pub(super) fn ground_term(term: &Expr<'_>) -> Answer<String> {
    evaluate(term, &BTreeMap::new()).map(model_term)
}

fn model_term(value: Value) -> String {
    match value {
        Value::Bool(value) => value.to_string(),
        Value::Text(bytes) => crate::text::quote(&bytes, true),
        Value::Int(value) => {
            let value = value.to_string();
            value
                .strip_prefix('-')
                .map(|absolute| format!("(- {absolute})"))
                .unwrap_or(value)
        }
        Value::Variant(symbol, fields) if fields.is_empty() => symbol,
        Value::Variant(symbol, fields) => {
            let fields = fields
                .into_iter()
                .map(model_term)
                .collect::<Vec<_>>()
                .join(" ");
            format!("({symbol} {fields})")
        }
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
            token if super::query::text::is_literal(token) => super::query::text::decode(token)
                .map(|bytes| Value::Text(bytes.into()))
                .ok_or_else(|| "invalid text in verified term".into()),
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
    if let Some((text, position)) = super::query::text::byte_arguments(term) {
        let value = evaluate(text, bindings)?;
        let index = evaluate(position, bindings)?.integer()?;
        return Ok(Value::Int(value.byte_at(index)?));
    }
    if let Some((text, first, last)) = super::query::text::slice_arguments(term) {
        let value = evaluate(text, bindings)?;
        let first = evaluate(first, bindings)?.integer()?;
        let last = evaluate(last, bindings)?.integer()?;
        return value.byte_slice(first, last, true);
    }
    let value = match (operator, args) {
        ("let", [Expr::List(locals), body]) => {
            let mut local = BTreeMap::new();
            for binding in locals.iter() {
                let Expr::List(pair) = binding else {
                    return Err("invalid verified let binding".into());
                };
                let [Expr::Atom(name), value] = pair.as_slice() else {
                    return Err("invalid verified let binding".into());
                };
                if local
                    .insert((*name).to_owned(), evaluate(value, bindings)?)
                    .is_some()
                {
                    return Err("duplicate verified let binding".into());
                }
            }
            let mut extended = bindings.clone();
            extended.extend(local);
            return evaluate(body, &extended);
        }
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
        ("str.++", [left, right]) => {
            return evaluate(left, bindings)?.concatenate(evaluate(right, bindings)?);
        }
        ("str.len", [subject]) => Value::Int(evaluate(subject, bindings)?.byte_length()? * 2),
        (selector, [subject]) => return field(selector, evaluate(subject, bindings)?),
        (_, [left, right]) => {
            let left = evaluate(left, bindings)?.integer()?;
            let right = evaluate(right, bindings)?.integer()?;
            match operator {
                "+" => Value::Int(left + right),
                "-" => Value::Int(left - right),
                "*" => Value::Int(left * right),
                "div" | "mod" => {
                    let (quotient, remainder) = crate::value::euclidean_division(&left, &right)?;
                    Value::Int(if operator == "div" {
                        quotient
                    } else {
                        remainder
                    })
                }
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
