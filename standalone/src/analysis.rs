use crate::ir::Answer;
use crate::{project, seed, solver};
use serde::Deserialize;
use std::path::Path;

#[derive(Deserialize)]
struct Compatibility {
    compatible: bool,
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
    let function = function
        .map(|name| name.to_str().ok_or("function name is not UTF-8"))
        .transpose()?
        .unwrap_or_default();
    let project = project::verification_source(project)?;
    print(seed::compiler()?.text_entry(
        "a_analyze_contracts",
        &[&project, function.as_bytes()],
        &mut solver::solve,
    )?)
}

fn print(report: Vec<u8>) -> Answer<()> {
    let report = String::from_utf8(report).map_err(|error| error.to_string())?;
    println!("{report}");
    Ok(())
}
