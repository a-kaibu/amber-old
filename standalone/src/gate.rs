use crate::filesystem::atomic_write;
use crate::ir::{Answer, Program};
use crate::proof::{self, Executable, TestReport};
use crate::{project, read, seed};
use std::path::{Path, PathBuf};

pub fn default_baseline(project: &Path) -> PathBuf {
    if project.is_dir() {
        return project.join("amber.approved");
    }
    let mut name = project.as_os_str().to_owned();
    name.push(".approved");
    PathBuf::from(name)
}

pub fn snapshot(project: &Path, output: &Path) -> Answer<()> {
    let input = project::with_tests(project)?;
    let baseline = proof::snapshot(&seed::compiler()?, &input)?;
    atomic_write(output, &baseline, None)
}

pub fn run(project: &Path, baseline: &Path, options: &[PathBuf]) -> Answer<()> {
    if options.len() > 1 {
        return Err("usage: amber-standalone gate PROJECT BASELINE [VERIFIED_IR_OUTPUT]".into());
    }
    let compiler = seed::compiler()?;
    let input = project::with_tests(project)?;
    validate(&compiler, &input, &read(baseline)?)?;
    if let Some(output) = options.first() {
        let implementation = without_tests(&input);
        atomic_write(
            output,
            &Executable::emit_project(&compiler, &implementation, None)?,
            None,
        )?;
    }
    println!("Amber gate passed");
    Ok(())
}

pub fn validate(program: &Program, input: &[u8], approved: &[u8]) -> Answer<()> {
    if proof::snapshot(program, input)? != approved {
        return Err(
            "baseline mismatch: public interface, refinements, properties, or tests changed".into(),
        );
    }
    if input.contains(&28) {
        let report: TestReport =
            Executable::load_tests(program, input, "\n", None)?.test(100, None, None)?;
        if !report.ok {
            let report = serde_json::to_string(&report).map_err(|error| error.to_string())?;
            return Err(format!("E_GATE_TEST: approved tests failed\n{report}"));
        }
    }
    Ok(())
}

fn without_tests(input: &[u8]) -> Vec<u8> {
    let mut implementation = Vec::new();
    for (index, module) in input.split(|byte| *byte == 29).enumerate() {
        if index != 0 {
            implementation.push(29);
        }
        if let Some(source) = module.split(|byte| *byte == 28).next() {
            implementation.extend_from_slice(source);
        }
    }
    implementation
}
