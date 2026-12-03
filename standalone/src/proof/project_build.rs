use super::{Answer, Path, Program, with_cache};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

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

type ModuleResult = (usize, Answer<Vec<u8>>);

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
    let next = AtomicUsize::new(0);
    let modules = std::thread::scope(|scope| -> Answer<Vec<Vec<u8>>> {
        let schema = &schema;
        let ranges = &ranges;
        let next = &next;
        let workers = workers.min(ranges.len());
        let mut tasks = Vec::with_capacity(workers);
        for _ in 0..workers {
            let worker = std::thread::Builder::new()
                .spawn_scoped(scope, move || {
                    module_results(source, schema, ranges, next, cache, entry)
                })
                .map_err(|error| format!("could not start a module verifier: {error}"))?;
            tasks.push(worker);
        }
        let mut modules = Vec::with_capacity(ranges.len());
        for task in tasks {
            modules.extend(task.join().map_err(|_| "module verifier panicked")??);
        }
        modules.sort_unstable_by_key(|(index, _)| *index);
        modules.into_iter().map(|(_, result)| result).collect()
    })?;
    Ok(Some(Project { schema, modules }))
}

fn module_results(
    source: &[u8],
    schema: &[u8],
    ranges: &[Range<usize>],
    next: &AtomicUsize,
    cache: Option<&Path>,
    entry: &str,
) -> Answer<Vec<ModuleResult>> {
    let compiler = crate::seed::compiler()?;
    with_cache(cache, |solver| {
        Ok(std::iter::from_fn(|| {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let range = ranges.get(index)?;
            let result = compiler.text_entry(
                entry,
                &[
                    source,
                    schema,
                    range.start.to_string().as_bytes(),
                    range.end.to_string().as_bytes(),
                ],
                solver,
            );
            if result.is_err() {
                // Source-order assignment means all earlier modules are already in flight or finished.
                next.fetch_max(ranges.len(), Ordering::Relaxed);
            }
            Some((index, result))
        })
        .collect())
    })
}
