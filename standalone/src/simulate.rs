use crate::filesystem::atomic_write;
use crate::ir::Answer;
use crate::proof::{Executable, FaultPlan, Recording};
use crate::{project, seed};
use serde::Serialize;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};

pub fn parse_args(raw: &str) -> Answer<Vec<Json>> {
    serde_json::from_str(raw).map_err(|_| "E_INPUT: expected a JSON array of arguments".into())
}

pub fn parse_faults(raw: &str) -> Answer<FaultPlan> {
    FaultPlan::parse(serde_json::from_str(raw).map_err(|error| format!("E_FAULT_PLAN: {error}"))?)
}

pub fn sweep(source: &Path, entry: &Path, options: &[PathBuf]) -> Answer<()> {
    let entry = entry.to_str().ok_or("entry name is not UTF-8")?;
    let mut args = Vec::new();
    let mut start = 0;
    let mut count = 100;
    let mut faults = FaultPlan::default();
    let mut record = None;
    let mut options = options.iter();
    while let Some(flag) = options.next() {
        let flag = flag.to_str().ok_or("sweep option is not UTF-8")?;
        let value = options
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        if flag == "--record" {
            record = Some(value.as_path());
            continue;
        }
        let value = value.to_str().ok_or("sweep option value is not UTF-8")?;
        match flag {
            "--args" => args = parse_args(value)?,
            "--start-seed" => start = value.parse().map_err(|_| "invalid --start-seed")?,
            "--seeds" => count = value.parse().map_err(|_| "invalid --seeds")?,
            "--faults" => faults = parse_faults(value)?,
            _ => return Err(format!("unknown sweep option {flag}")),
        }
    }
    let module = Executable::load(&seed::compiler()?, &project::verification_source(source)?)?;
    let result = module.sweep(entry, &args, start, count, &faults)?;
    report(&result, result.first_failure.as_ref(), record)
}

pub fn simulate(source: &Path, options: &[PathBuf]) -> Answer<()> {
    let (name, options) = match options {
        [name, rest @ ..] if !name.to_string_lossy().starts_with('-') => (
            Some(name.to_str().ok_or("scenario name is not UTF-8")?),
            rest,
        ),
        options => (None, options),
    };
    let record = match options {
        [] => None,
        [flag, path] if flag == Path::new("--record") => Some(path.as_path()),
        _ => return Err("usage: amber-standalone simulate PROJECT [NAME] [--record FILE]".into()),
    };
    let module = Executable::load(&seed::compiler()?, &project::with_tests(source)?)?;
    if let Some(name) = name {
        let result = module.simulate(name)?;
        return report(&result, result.first_failure.as_ref(), record);
    }
    let result = module.simulations()?;
    let failure = result
        .failed
        .as_ref()
        .and_then(|name| result.scenarios.get(name))
        .and_then(|scenario| scenario.first_failure.as_ref());
    report(&result, failure, record)
}

fn report(
    result: &impl Serialize,
    failure: Option<&Recording>,
    record: Option<&Path>,
) -> Answer<()> {
    if let (Some(failure), Some(path)) = (failure, record) {
        write_record(path, failure)?;
    }
    println!(
        "{}",
        serde_json::to_string(result).map_err(|error| error.to_string())?
    );
    if failure.is_some() {
        return Err("simulation invariant failed".into());
    }
    Ok(())
}

pub fn write_record(path: &Path, record: &impl Serialize) -> Answer<()> {
    if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    let data = serde_json::to_string(record).map_err(|error| error.to_string())? + "\n";
    atomic_write(path, data.as_bytes(), None)
}
