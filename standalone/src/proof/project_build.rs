use super::{Answer, Path, Program, with_cache};
use std::ops::Range;

const SCHEMA: &str = "a_verified_project_schema";
const EMIT: &str = "a_verified_module_plan";
const CHECK: &str = "a_verified_module_check";

pub(super) fn check(program: &Program, source: &[u8], cache: Option<&Path>) -> Answer<bool> {
    execute(program, source, cache, CHECK).map(|result| result.is_some())
}

pub(super) fn emit(
    program: &Program,
    source: &[u8],
    cache: Option<&Path>,
) -> Answer<Option<Vec<u8>>> {
    let Some(project) = execute(program, source, cache, EMIT)? else {
        return Ok(None);
    };
    let mut result = b"{\"schema\":".to_vec();
    result.extend_from_slice(crate::text::quote(&project.schema, false).as_bytes());
    result.extend(b",\"functions\":{");
    let mut separator = false;
    for part in project.modules.into_iter().filter(|part| !part.is_empty()) {
        if separator {
            result.extend(b", ");
        }
        result.extend(part);
        separator = true;
    }
    result.extend(b"}}");
    Ok(Some(result))
}

struct Project {
    schema: Vec<u8>,
    modules: Vec<Vec<u8>>,
}

fn execute(
    program: &Program,
    source: &[u8],
    cache: Option<&Path>,
    entry: &str,
) -> Answer<Option<Project>> {
    if source.first() != Some(&30) {
        return Ok(None);
    }
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(4);
    if workers < 2
        || program.check_text_entry(SCHEMA, 1).is_err()
        || program.check_text_entry(entry, 4).is_err()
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
    let modules = std::thread::scope(|scope| {
        let schema = &schema;
        let mut tasks = Vec::with_capacity(workers);
        for batch in ranges.chunks(ranges.len().div_ceil(workers)) {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    module_results(source, schema, batch, cache, entry)
                })
                .map_err(|error| format!("could not start a module verifier: {error}"))?;
            tasks.push(worker);
        }
        let mut modules = Vec::with_capacity(ranges.len());
        for task in tasks {
            modules.extend(task.join().map_err(|_| "module verifier panicked")??);
        }
        Ok::<_, String>(modules)
    })?;
    Ok(Some(Project { schema, modules }))
}

fn module_results(
    source: &[u8],
    schema: &[u8],
    ranges: &[Range<usize>],
    cache: Option<&Path>,
    entry: &str,
) -> Answer<Vec<Vec<u8>>> {
    let compiler = crate::seed::compiler()?;
    with_cache(cache, |solver| {
        ranges
            .iter()
            .map(|range| {
                compiler.text_entry(
                    entry,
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
