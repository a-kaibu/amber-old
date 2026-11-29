use super::{Answer, Path, Program};
use crate::proof::with_cache;
use std::ops::Range;

const SCHEMA: &str = "a_verified_project_schema";
const MODULE: &str = "a_verified_module_plan";

pub(super) fn emit(
    program: &Program,
    source: &[u8],
    cache: Option<&Path>,
) -> Answer<Option<Vec<u8>>> {
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4);
    if workers < 2
        || source.first() != Some(&30)
        || program.check_text_entry(SCHEMA, 1).is_err()
        || program.check_text_entry(MODULE, 4).is_err()
    {
        return Ok(None);
    }
    let mut start = 0;
    let mut ranges = Vec::new();
    for (offset, _) in source.iter().enumerate().filter(|&(_, byte)| *byte == 29) {
        ranges.push(start..offset);
        start = offset;
    }
    if ranges.is_empty() {
        return Ok(None);
    }
    ranges.push(start..source.len());

    let schema = with_cache(cache, |solver| {
        program.text_entry(SCHEMA, &[source], solver)
    })?;
    let mut result = b"{\"schema\":".to_vec();
    result.extend_from_slice(crate::text::quote(&schema, false).as_bytes());
    result.extend(b",\"functions\":{");
    let parts = std::thread::scope(|scope| {
        let schema = &schema;
        let mut tasks = Vec::with_capacity(workers);
        for batch in ranges.chunks(ranges.len().div_ceil(workers)) {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, move || module_plans(source, schema, batch, cache))
                .map_err(|error| format!("could not start a module verifier: {error}"))?;
            tasks.push(worker);
        }
        tasks
            .into_iter()
            .map(|task| task.join().map_err(|_| "module verifier panicked")?)
            .collect::<Answer<Vec<_>>>()
    })?;
    let mut separator = false;
    for part in parts.into_iter().flatten().filter(|part| !part.is_empty()) {
        if separator {
            result.extend(b", ");
        }
        result.extend(part);
        separator = true;
    }
    result.extend(b"}}");
    Ok(Some(result))
}

fn module_plans(
    source: &[u8],
    schema: &[u8],
    ranges: &[Range<usize>],
    cache: Option<&Path>,
) -> Answer<Vec<Vec<u8>>> {
    let compiler = crate::seed::compiler()?;
    with_cache(cache, |solver| {
        ranges
            .iter()
            .map(|range| {
                compiler.text_entry(
                    MODULE,
                    &[
                        source,
                        schema,
                        range.start.to_string().as_bytes(),
                        range.end.to_string().as_bytes(),
                    ],
                    solver,
                )
            })
            .collect()
    })
}
