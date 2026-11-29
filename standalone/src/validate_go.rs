mod lex;
mod semantics;
mod syntax;
mod trace;

use crate::filesystem::atomic_write;
use crate::ir::{Answer, Program};
use crate::{project, read, seed, solver};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Oracle {
    schema: String,
    functions: BTreeMap<String, Option<Function>>,
}

#[derive(Deserialize)]
struct Function {
    parameters: Vec<Parameter>,
    assumptions: String,
    sort: Sort,
    #[serde(default)]
    result: String,
    #[serde(default)]
    effects: Vec<trace::Capability>,
    #[serde(default)]
    trace_body: Json,
    foreign_guarantee: Option<String>,
}

impl Function {
    fn has_body(&self) -> bool {
        self.foreign_guarantee.is_none()
    }
}

#[derive(Deserialize)]
struct Parameter {
    name: String,
    sort: Sort,
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
enum Sort {
    Int,
    Bool,
    String,
    #[serde(skip)]
    OptionInt,
    #[serde(skip)]
    PairBool,
}

impl Sort {
    fn read(name: &str) -> Answer<Self> {
        match name {
            "Int" => Ok(Self::Int),
            "Bool" => Ok(Self::Bool),
            "String" => Ok(Self::String),
            "Variant" => Ok(Self::OptionInt),
            _ => Err(format!("unsupported Go scalar type {name}")),
        }
    }

    fn smt(self) -> &'static str {
        match self {
            Self::Int => "Int",
            Self::Bool => "Bool",
            Self::String => "String",
            Self::OptionInt => "(AmberOption Int)",
            Self::PairBool => "(AmberPair Bool Bool)",
        }
    }
}

pub fn emit(project: &Path, output: &Path) -> Answer<()> {
    let project = project::verification_source(project)?;
    let bytes = go_source(&seed::compiler()?, &project)?;
    atomic_write(output, &bytes, None)
}

pub fn emit_package(project: &Path, package: &Path, output: &Path) -> Answer<()> {
    let package = package.to_str().ok_or("Go package name is not UTF-8")?;
    if !lex::identifier(package) || matches!(package, "main" | "_") {
        return Err("expected a Go package identifier other than main".into());
    }
    let project = project::verification_source(project)?;
    let bytes = seed::compiler()?.text_entry(
        "a_emit_package",
        &[&project, package.as_bytes()],
        &mut solver::solve,
    )?;
    atomic_write(output, &bytes, None)
}

fn go_source(program: &Program, project: &[u8]) -> Answer<Vec<u8>> {
    program.text_entry("a_main", &[project], &mut solver::solve)
}

pub fn run(project: &Path, candidate: &Path, options: &[PathBuf]) -> Answer<()> {
    let strict = match options {
        [] => false,
        [flag] if flag == Path::new("--strict") => true,
        _ => return Err("usage: amber-standalone validate-go PROJECT SOURCE.go [--strict]".into()),
    };
    let program = seed::compiler()?;
    let source = project::verification_source(project)?;
    let reference = program.text_entry(
        "a_verified_scalar_module",
        &[&source, b"trace"],
        &mut solver::solve,
    )?;
    let reference: Oracle = serde_json::from_slice(&reference)
        .map_err(|error| format!("invalid Amber equivalence conditions: {error}"))?;
    let generated = go_source(&program, &source)?;
    let candidate = read(candidate)?;
    let expected = Layout::read(go_text(&generated)?, &reference.functions)?;
    let proposed = Layout::read(go_text(&candidate)?, &reference.functions)?;
    if expected.envelope != proposed.envelope {
        return Err("E_GO_LAYOUT: candidate changed generated imports, entry points, signatures or unsupported code".into());
    }
    let mut unverified = BTreeMap::new();
    let mut verified = Vec::new();
    let mut externals = Vec::new();
    let mut bodies = BTreeMap::new();
    let mut amber_bodies = BTreeMap::new();
    for (name, function) in &reference.functions {
        let Some(function) = function else {
            unverified.insert(
                name.as_str(),
                "function uses effects or non-scalar types".to_owned(),
            );
            continue;
        };
        if !function.has_body() {
            externals.push(name);
            continue;
        }
        if let Ok(body) = syntax::amber_body(&function.trace_body) {
            amber_bodies.insert(name.as_str(), body);
        }
        let body = &proposed.bodies[name.as_str()];
        match syntax::body(body) {
            Ok(body) => {
                bodies.insert(name.as_str(), body);
            }
            Err(error) if expected.bodies[name.as_str()] == *body => {
                unverified.insert(name.as_str(), error);
            }
            Err(error) => {
                return Err(format!(
                    "E_GO_UNVERIFIED: unsupported changed body of {name}: {error}"
                ));
            }
        }
    }
    for (name, function) in reference
        .functions
        .iter()
        .filter_map(|(name, func)| func.as_ref().map(|func| (name, func)))
        .filter(|(_, func)| func.has_body())
    {
        if unverified.contains_key(name.as_str()) {
            continue;
        }
        let query = match compare(name, &reference, function, &amber_bodies, &bodies) {
            Ok(query) => query,
            Err(error) if expected.bodies[name.as_str()] == proposed.bodies[name.as_str()] => {
                unverified.insert(name, error);
                continue;
            }
            Err(error) => {
                return Err(format!(
                    "E_GO_UNVERIFIED: invalid changed body of {name}: {error}"
                ));
            }
        };
        match solver::solve(query.as_bytes()) {
            Ok(answer) if answer.starts_with(b"unsat\n") => verified.push(name),
            Ok(answer) if answer.starts_with(b"sat\n") => {
                let witness = solver::solve(format!("{query}(get-model)\n").as_bytes())?;
                let mismatch = if function.effects.is_empty() {
                    "Go behavior differs"
                } else {
                    "symbolic effect model distinguishes the Go result, call safety or ordered trace"
                };
                return Err(format!(
                    "E_GO_EQUIVALENCE: {mismatch} for {name}\n{}",
                    String::from_utf8_lossy(&witness)
                ));
            }
            Ok(answer) => {
                unverified.insert(name, String::from_utf8_lossy(&answer).trim().to_owned());
            }
            Err(error) => {
                unverified.insert(name, error);
            }
        }
    }
    if strict && !unverified.is_empty() {
        return Err(format!("E_GO_UNVERIFIED: {}", json!(unverified)));
    }
    let mut result = json!({"verified": verified, "unverified": unverified});
    if !externals.is_empty() {
        result["checked_externals"] = json!(externals);
    }
    println!("{result}");
    Ok(())
}

fn go_text(bytes: &[u8]) -> Answer<&str> {
    std::str::from_utf8(bytes).map_err(|_| "E_GO_LAYOUT: Go source is not UTF-8".into())
}

fn compare(
    name: &str,
    reference: &Oracle,
    function: &Function,
    amber: &BTreeMap<&str, syntax::Block<'_>>,
    go: &BTreeMap<&str, syntax::Block<'_>>,
) -> Answer<String> {
    if function.effects.is_empty() {
        let value = semantics::derive(name, &reference.functions, go)?;
        return obligation(&reference.schema, function, &value, &function.result, None);
    }
    let (original, expected) =
        semantics::derive_trace(name, &reference.functions, amber, semantics::Dialect::Amber)?;
    let (candidate, proposed) =
        semantics::derive_trace(name, &reference.functions, go, semantics::Dialect::Go)?;
    let trace = expected.equivalent(&proposed)?;
    let assumptions = expected.assumptions();
    obligation(
        &reference.schema,
        function,
        &candidate,
        &original.term,
        Some((&trace, &assumptions)),
    )
}

fn obligation(
    schema: &str,
    function: &Function,
    value: &semantics::Value,
    expected: &str,
    trace: Option<(&str, &str)>,
) -> Answer<String> {
    let mut query = format!("(set-option :timeout 5000)\n{schema}");
    if trace.is_some() {
        query.push_str(trace::DECLARATIONS);
    }
    for parameter in &function.parameters {
        writeln!(
            query,
            "(declare-const {} {})",
            parameter.name,
            parameter.sort.smt()
        )
        .map_err(|error| error.to_string())?;
    }
    let (effect_equality, environment) = trace.unwrap_or(("true", "true"));
    writeln!(
        query,
        "(assert (and {} {} (not (and {} (= {} {}) {}))))\n(check-sat)",
        function.assumptions, environment, value.safe, value.term, expected, effect_equality
    )
    .map_err(|error| error.to_string())?;
    Ok(query)
}

struct Layout<'a> {
    envelope: Vec<&'a str>,
    bodies: BTreeMap<&'a str, Vec<&'a str>>,
}

impl<'a> Layout<'a> {
    fn read(source: &'a str, functions: &BTreeMap<String, Option<Function>>) -> Answer<Self> {
        let tokens = lex::tokens(source)?;
        let mut envelope = Vec::new();
        let mut bodies = BTreeMap::new();
        let mut depth = 0usize;
        let mut position = 0;
        while let Some(&token) = tokens.get(position) {
            if token == "func"
                && depth == 0
                && let Some(&name) = tokens.get(position + 1)
                && functions
                    .get(name)
                    .and_then(Option::as_ref)
                    .is_some_and(Function::has_body)
            {
                let open = tokens[position + 2..]
                    .iter()
                    .position(|token| *token == "{")
                    .map(|offset| position + 2 + offset)
                    .ok_or("E_GO_LAYOUT: Go function has no body")?;
                let end = close_brace(&tokens, open)?;
                if bodies.insert(name, tokens[open..=end].to_vec()).is_some() {
                    return Err(format!("E_GO_LAYOUT: duplicate Go body for {name}"));
                }
                envelope.extend_from_slice(&tokens[position..=open]);
                envelope.push("}");
                position = end + 1;
                continue;
            }
            update_depth(token, &mut depth)?;
            if token != ";"
                || !tokens
                    .get(position + 1)
                    .is_some_and(|token| matches!(*token, ")" | "}"))
            {
                envelope.push(token);
            }
            position += 1;
        }
        if depth != 0 {
            return Err("E_GO_LAYOUT: unclosed block".into());
        }
        for (name, function) in functions {
            if function.as_ref().is_some_and(Function::has_body)
                && !bodies.contains_key(name.as_str())
            {
                return Err(format!("E_GO_LAYOUT: missing generated function {name}"));
            }
        }
        Ok(Self { envelope, bodies })
    }
}

fn close_brace(tokens: &[&str], open: usize) -> Answer<usize> {
    let mut depth = 0;
    for (offset, token) in tokens[open..].iter().enumerate() {
        update_depth(token, &mut depth)?;
        if depth == 0 {
            return Ok(open + offset);
        }
    }
    Err("E_GO_LAYOUT: unclosed function body".into())
}

fn update_depth(token: &str, depth: &mut usize) -> Answer<()> {
    match token {
        "{" => *depth += 1,
        "}" => {
            *depth = depth
                .checked_sub(1)
                .ok_or("E_GO_LAYOUT: unexpected closing brace")?
        }
        _ => {}
    }
    Ok(())
}
