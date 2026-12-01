mod induction;
mod lex;
mod semantics;
mod sort;
mod syntax;
mod trace;

use crate::filesystem::atomic_write;
use crate::ir::{Answer, Program};
use crate::{project, read, seed, solver};
use induction::{Facts, Induction};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use sort::Sort;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Oracle {
    schema: String,
    functions: BTreeMap<String, Option<Function>>,
    #[serde(skip)]
    types: BTreeMap<String, Sort>,
}

impl Oracle {
    fn index_types(&mut self) {
        sort::index(&Sort::OptionInt, &mut self.types);
        sort::index(&Sort::PairBool, &mut self.types);
        for function in self.functions.values().flatten() {
            sort::index(&function.sort, &mut self.types);
            for parameter in &function.parameters {
                sort::index(&parameter.sort, &mut self.types);
            }
            sort::index_constructors(&function.trace_body, &mut self.types);
        }
    }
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
    #[serde(default)]
    fault_safe: Option<bool>,
    foreign_guarantee: Option<String>,
    measure: Option<Measure>,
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

#[derive(Deserialize)]
struct Measure {
    value: String,
    safe: String,
    contract: String,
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
    let mut reference: Oracle = serde_json::from_slice(&reference)
        .map_err(|error| format!("invalid Amber equivalence conditions: {error}"))?;
    reference.index_types();
    let generated = go_source(&program, &source)?;
    let candidate = read(candidate)?;
    let expected = Layout::read(go_text(&generated)?, &reference.functions)?;
    let proposed = Layout::read(go_text(&candidate)?, &reference.functions)?;
    if expected.envelope != proposed.envelope {
        return Err("E_GO_LAYOUT: candidate changed generated imports, entry points, signatures or unsupported code".into());
    }
    let induction = Induction::new(&reference, &expected, &proposed);
    let mut unverified = BTreeMap::new();
    let mut verified = Vec::new();
    let mut dependencies = BTreeMap::new();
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
        let (obligations, used) = match compare(
            name,
            &reference,
            function,
            &amber_bodies,
            &bodies,
            &induction,
        ) {
            Ok(obligations) => obligations,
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
        let mut unsupported = None;
        let mut expansion_error = None;
        for query in obligations.queries() {
            let query = match query {
                Ok(query) => query,
                Err(error) => {
                    expansion_error.get_or_insert(error);
                    continue;
                }
            };
            match solver::solve(query.as_bytes()) {
                Ok(answer) if answer.starts_with(b"unsat\n") => {}
                Ok(answer) if answer.starts_with(b"sat\n") => {
                    let witness = solver::solve(format!("{query}(get-model)\n").as_bytes())?;
                    let mismatch = if !used.functions.is_empty() {
                        "recursive equivalence or decrease could not be established"
                    } else if function.effects.is_empty() {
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
                    unsupported
                        .get_or_insert_with(|| String::from_utf8_lossy(&answer).trim().to_owned());
                }
                Err(error) => {
                    unsupported.get_or_insert(error);
                }
            }
        }
        if let Some(error) = expansion_error {
            if expected.bodies[name.as_str()] != proposed.bodies[name.as_str()] {
                return Err(format!(
                    "E_GO_UNVERIFIED: invalid changed body of {name}: {error}"
                ));
            }
            unsupported = Some(error);
        }
        if let Some(error) = unsupported {
            unverified.insert(name, error);
        } else {
            dependencies.insert(name.as_str(), used.functions);
            verified.push(name);
        }
    }
    // An induction hypothesis is valid only if the assumed function has also
    // passed its proof. Remove dependent results until the verified set closes.
    loop {
        let previous = verified.len();
        let available = verified
            .iter()
            .copied()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        verified.retain(|name| {
            let missing = dependencies[name.as_str()]
                .iter()
                .find(|callee| !available.contains(callee.as_str()));
            if let Some(missing) = missing {
                unverified.insert(
                    name.as_str(),
                    format!("induction depends on unverified {missing}"),
                );
            }
            missing.is_none()
        });
        if previous == verified.len() {
            break;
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
    induction: &Induction,
) -> Answer<(Obligations, Facts)> {
    if function.effects.is_empty() && !function.result.is_empty() && !induction.contains(name) {
        let (value, used) = semantics::derive(name, reference, go, induction)?;
        let equality = trace::equal(&value.term, &function.result);
        return obligations(
            &reference.schema,
            function,
            [value.safe, equality],
            None,
            induction,
            &used,
        )
        .map(|queries| (queries, used));
    }
    let terms = trace::Terms::default();
    let (original, expected, mut used) = semantics::derive_trace(
        name,
        reference,
        amber,
        semantics::Dialect::Amber,
        induction,
        terms.clone(),
    )?;
    let (candidate, proposed, used_by_go) = semantics::derive_trace(
        name,
        reference,
        go,
        semantics::Dialect::Go,
        induction,
        terms.clone(),
    )?;
    // The compiler has already checked the source's safety. An identical
    // check in Go follows from it unless the source interpretation assumed
    // induction hypotheses, in which case we discharge that check below.
    let candidate_safe = if terms.identical(&candidate.safe, &original.safe)? {
        "true".into()
    } else {
        candidate.safe
    };
    let original_safe = if used.functions.is_empty() {
        "true".into()
    } else {
        original.safe
    };
    used.merge(used_by_go)?;
    let same_trace = expected.equivalence_conditions(&proposed)?;
    let assumptions = expected.assumptions();
    let equality = if terms.identical(&candidate.term, &original.term)? {
        "true".into()
    } else {
        trace::equal(&candidate.term, &original.term)
    };
    obligations(
        &reference.schema,
        function,
        same_trace
            .into_iter()
            .chain([original_safe, candidate_safe, equality]),
        Some((&assumptions, &terms)),
        induction,
        &used,
    )
    .map(|queries| (queries, used))
}

struct Obligations {
    prefix: String,
    conditions: Vec<Answer<String>>,
}

impl Obligations {
    fn queries(self) -> impl Iterator<Item = Answer<String>> {
        self.conditions
            .into_iter()
            .map(move |term| term.map(|term| format!("{}{term})))\n(check-sat)\n", self.prefix)))
    }
}

fn obligations(
    schema: &str,
    function: &Function,
    conditions: impl IntoIterator<Item = String>,
    environment: Option<(&str, &trace::Terms)>,
    induction: &Induction,
    used: &Facts,
) -> Answer<Obligations> {
    let mut header = format!("(set-option :timeout 5000)\n{schema}");
    header.push_str(&induction.declarations);
    if environment.is_some() {
        header.push_str(trace::DECLARATIONS);
    }
    if function.effects.contains(&trace::Capability::Storage) {
        writeln!(
            header,
            "(declare-const {} (Array Int Int))",
            trace::INITIAL_STORAGE
        )
        .map_err(|error| error.to_string())?;
    }
    for parameter in &function.parameters {
        writeln!(
            header,
            "(declare-const {} {})",
            parameter.name,
            parameter.sort.smt()
        )
        .map_err(|error| error.to_string())?;
    }
    if let Some((_, terms)) = environment {
        terms.append_to(&mut header);
    }
    for contract in &used.contracts {
        writeln!(header, "(assert {contract})").map_err(|error| error.to_string())?;
    }
    let assumptions = &function.assumptions;
    let surroundings = environment.map_or("true", |(assumptions, _)| assumptions);
    // Check each trace event, call safety and return condition separately.
    let conditions = conditions
        .into_iter()
        .filter(|term| term != "true")
        .map(|term| {
            if let Some((_, terms)) = environment {
                terms.check_expansion(
                    [assumptions.as_str(), surroundings, term.as_str()]
                        .into_iter()
                        .chain(used.contracts.iter().map(String::as_str)),
                )?;
            }
            Ok(term)
        })
        .collect();
    write!(header, "(assert (and {assumptions} {surroundings} (not ")
        .map_err(|error| error.to_string())?;
    Ok(Obligations {
        prefix: header,
        conditions,
    })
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
