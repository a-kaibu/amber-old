use crate::ir::{Answer, Program};
use crate::{compile, lint, project, proof, read, seed, solver};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
struct Compatibility {
    compatible: bool,
}

#[derive(Serialize)]
pub struct Diagnostic<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'a str>,
    pub message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterexample: Option<BTreeMap<&'a str, serde_json::Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hole: Option<Hole<'a>>,
}

#[derive(Serialize)]
struct Hole<'a> {
    name: &'a str,
    expected_type: &'a str,
    scope: BTreeMap<&'a str, &'a str>,
    allowed_effects: Vec<&'a str>,
}

pub fn check(
    source: &Path,
    options: &[PathBuf],
    mut json_output: bool,
    lint_mode: bool,
) -> Answer<bool> {
    let command = if lint_mode { "lint" } else { "check" };
    let mut cache = None;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        if option == Path::new("--json") && !json_output {
            json_output = true;
        } else if option == Path::new("--cache") && cache.is_none() {
            cache = Some(
                options
                    .next()
                    .ok_or("missing proof cache directory")?
                    .as_path(),
            );
        } else {
            return Err(format!(
                "usage: amber-standalone {command} PROJECT [--cache DIRECTORY] [--json]"
            ));
        }
    }
    let result = if lint_mode {
        lint_project(source, cache)
    } else {
        verify(source, cache).map(|()| Vec::new())
    };
    if json_output {
        let (success, diagnostics) = match result {
            Ok(findings) => (findings.is_empty(), json!(findings)),
            Err(message) => (false, json!([diagnostic(&message)])),
        };
        println!("{}", json!({"ok": success, "diagnostics": diagnostics}));
        return Ok(success);
    }
    let findings = result?;
    for finding in &findings {
        println!(
            "{}:{}:{}: {}: {}",
            finding.path.display(),
            finding.line,
            finding.column,
            finding.code,
            finding.message
        );
    }
    if findings.is_empty() {
        println!(
            "{}",
            if lint_mode {
                "Amber source linted"
            } else {
                "Amber source checked"
            }
        );
    }
    Ok(findings.is_empty())
}

fn lint_project(source: &Path, cache: Option<&Path>) -> Answer<Vec<lint::Finding>> {
    let (input, files) = project::pack_mapped(source, true, &[], &read)?;
    let compiler = seed::compiler()?;
    verify_source(&compiler, &input, || {
        proof::verify(&compiler, &input, cache)
    })?;
    let mut findings = Vec::new();
    for file in files {
        let source =
            std::str::from_utf8(&input[file.range]).map_err(|_| "Amber source is not UTF-8")?;
        lint::inspect(&file.path, source, file.bom_bytes, &mut findings)?;
    }
    findings.sort_by(|a, b| (&a.path, a.byte, a.code).cmp(&(&b.path, b.byte, b.code)));
    Ok(findings)
}

fn verify(source: &Path, cache: Option<&Path>) -> Answer<()> {
    let compiler = seed::compiler()?;
    let input = project::verification_source(source)?;
    verify_source(&compiler, &input, || {
        proof::verify(&compiler, &input, cache)
    })
}

pub fn verify_source(
    compiler: &Program,
    input: &[u8],
    verify: impl FnOnce() -> Answer<()>,
) -> Answer<()> {
    if project::is_verified(compiler, input)? {
        verify()
    } else {
        Program::read(&compile(compiler, input)?).map(|_| ())
    }
}

pub fn diagnostic(message: &str) -> Diagnostic<'_> {
    let location = message
        .strip_prefix("byte ")
        .and_then(|message| message.split_once(": "))
        .and_then(|(offset, message)| offset.parse().ok().map(|byte| (byte, message)));
    let (byte, message) = location
        .map(|(byte, message)| (Some(byte), message))
        .unwrap_or((None, message));
    let code = message
        .split_once(": ")
        .map(|(code, _)| code)
        .filter(|code| {
            code.starts_with("E_")
                && code
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        });
    Diagnostic {
        byte,
        code,
        message,
        counterexample: proof::counterexample(message),
        hole: read_hole(message),
    }
}

fn read_hole(message: &str) -> Option<Hole<'_>> {
    let mut lines = message.lines();
    let name = lines.next()?.strip_prefix("E_HOLE: unfilled hole ?")?;
    let expected_type = lines.next()?.strip_prefix("expected type: ")?;
    let scope = lines.next()?.strip_prefix("scope: {")?.strip_suffix('}')?;
    let effects = lines
        .next()?
        .strip_prefix("allowed effects: {")?
        .strip_suffix('}')?;
    let mut parameters = BTreeMap::new();
    let mut depth = 0usize;
    let mut begin = 0;
    for (offset, character) in scope.char_indices().chain([(scope.len(), ',')]) {
        match character {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if let Some((name, kind)) = scope[begin..offset].trim().split_once(": ") {
                    parameters.insert(name, kind);
                }
                begin = offset + 1;
            }
            _ => {}
        }
    }
    let allowed_effects = effects
        .split(", ")
        .filter(|effect| !effect.is_empty())
        .collect();
    Some(Hole {
        name,
        expected_type,
        scope: parameters,
        allowed_effects,
    })
}

pub fn compare(current: &Path, previous: &Path) -> Answer<bool> {
    let current = project::verification_source(current)?;
    let previous = project::verification_source(previous)?;
    let report = seed::compiler()?.text_entry(
        "a_compare_versions",
        &[&current, &previous],
        &mut solver::solve,
    )?;
    let parsed: Compatibility = serde_json::from_slice(&report)
        .map_err(|error| format!("invalid compatibility report: {error}"))?;
    print(report)?;
    Ok(parsed.compatible)
}

pub fn spec_check(project: &Path, function: Option<&Path>) -> Answer<()> {
    inspect("a_analyze_contracts", project, function)
}

pub fn api(project: &Path, symbol: Option<&Path>) -> Answer<()> {
    inspect("a_semantic_api", project, symbol)
}

fn inspect(entry: &str, project: &Path, symbol: Option<&Path>) -> Answer<()> {
    let symbol = symbol
        .map(|name| name.to_str().ok_or("declaration name is not UTF-8"))
        .transpose()?
        .unwrap_or_default();
    let project = project::verification_source(project)?;
    print(seed::compiler()?.text_entry(
        entry,
        &[&project, symbol.as_bytes()],
        &mut solver::solve,
    )?)
}

fn print(report: Vec<u8>) -> Answer<()> {
    let report = String::from_utf8(report).map_err(|error| error.to_string())?;
    println!("{report}");
    Ok(())
}
