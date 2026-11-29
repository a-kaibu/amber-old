use crate::ir::Answer;
use crate::proof::{Executable, TestRecording};
use crate::{project, read, seed, simulate};
use std::path::{Path, PathBuf};

pub fn run(source: &Path, options: &[PathBuf], benchmark: bool) -> Answer<()> {
    let mut filter = "";
    let mut kind = if benchmark { "benchmark" } else { "" };
    let mut iterations = 100;
    let mut record = None;
    let mut replay = None;
    let mut cache = None;
    let mut options = options.iter();
    while let Some(flag) = options.next() {
        let flag = flag.to_str().ok_or("test option is not UTF-8")?;
        let value = options
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag {
            "--record" if !benchmark => record = Some(value.as_path()),
            "--replay" if !benchmark => replay = Some(TestRecording::parse(&read(value)?)?),
            "--cache" if !benchmark && cache.is_none() => cache = Some(value.as_path()),
            "--filter" => filter = value.to_str().ok_or("test filter is not UTF-8")?,
            "--kind" if !benchmark => {
                kind = value.to_str().ok_or("test kind is not UTF-8")?;
                if !matches!(kind, "" | "test" | "property" | "simulation" | "fuzz") {
                    return Err(format!("E_INPUT: unknown test kind {kind}"));
                }
            }
            "--iterations" if benchmark => {
                iterations = value
                    .to_str()
                    .and_then(|raw| raw.parse::<u32>().ok())
                    .filter(|count| *count != 0)
                    .ok_or("E_INPUT: iterations must be a positive unsigned 32-bit integer")?;
            }
            _ => return Err(format!("unknown test option {flag}")),
        }
    }
    if filter.contains('\n') {
        return Err("E_INPUT: test filter must be one line".into());
    }
    let selection = if let Some(recorded) = &replay {
        if record.is_some() || !kind.is_empty() || !filter.is_empty() {
            return Err(
                "E_TEST_REPLAY: --replay cannot be combined with --record, --kind or --filter"
                    .into(),
            );
        }
        format!("{}\n{}\nreplay", recorded.kind, recorded.name)
    } else {
        format!(
            "{kind}\n{filter}{}",
            if record.is_some() { "\nrecord" } else { "" }
        )
    };
    let input = project::with_tests(source)?;
    let executable = Executable::load_tests(&seed::compiler()?, &input, &selection, cache)?;
    let report = executable.test(iterations, replay.as_ref(), cache)?;
    if let (Some(path), Some(failure)) = (record, report.failure()) {
        simulate::write_record(path, &failure)?;
    }
    println!(
        "{}",
        serde_json::to_string(&report).map_err(|error| error.to_string())?
    );
    if !report.ok {
        return Err("tests failed".into());
    }
    Ok(())
}
