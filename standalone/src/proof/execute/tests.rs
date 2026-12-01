use super::simulation::{Event, parse_record};
use super::{EffectSources, Executable, FaultPlan, Function, Json, Layout, Recording, Run};
use crate::ir::Answer;
use crate::project::qualified_name;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;

mod cache;

#[derive(Deserialize, Serialize)]
pub(super) struct Target {
    name: String,
    kind: String,
    function: Option<Function>,
    #[serde(default)]
    cases: Vec<Vec<Json>>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TestRecording {
    schema: String,
    pub name: String,
    pub kind: String,
    arguments: Vec<Json>,
    seed: u32,
    #[serde(default, skip_serializing_if = "FaultPlan::is_empty")]
    faults: FaultPlan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    foreign_replay: Vec<Event>,
}

impl TestRecording {
    pub fn parse(bytes: &[u8]) -> Answer<Self> {
        let input: Self = parse_record(bytes, "E_TEST_REPLAY")?;
        if input.schema != "amber-test-v1"
            || !qualified_name(&input.name)
            || !matches!(
                input.kind.as_str(),
                "test" | "simulation" | "fuzz" | "property"
            )
            || matches!(input.kind.as_str(), "test" | "simulation") && !input.arguments.is_empty()
            || input
                .foreign_replay
                .iter()
                .any(|event| !qualified_name(&event.call) || event.call.starts_with("sim."))
        {
            return Err("E_TEST_REPLAY: expected a valid amber-test-v1 recording".into());
        }
        Ok(input)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    name: String,
    kind: String,
    ok: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    tested: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arguments: Vec<Json>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seed: Option<u32>,
    #[serde(default, skip_serializing_if = "FaultPlan::is_empty")]
    faults: FaultPlan,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_failure: Option<Recording>,
}

#[derive(Serialize)]
pub struct TestReport {
    pub ok: bool,
    results: Vec<Outcome>,
}

impl TestReport {
    pub fn failure(&self) -> Option<TestRecording> {
        self.results.iter().find_map(|result| {
            let first = result.first_failure.as_ref()?;
            Some(TestRecording {
                schema: "amber-test-v1".into(),
                name: result.name.clone(),
                kind: result.kind.clone(),
                arguments: result.arguments.clone(),
                seed: first.seed,
                faults: first.faults.clone(),
                foreign_replay: first.foreign_calls(),
            })
        })
    }
}

impl Executable {
    pub fn test(
        &self,
        iterations: u32,
        replay: Option<&TestRecording>,
        cache: Option<&Path>,
    ) -> Answer<TestReport> {
        let mut targets = self.0.tests.iter().collect::<Vec<_>>();
        targets.sort_by(|a, b| (&a.name, &a.kind).cmp(&(&b.name, &b.kind)));
        if let Some(record) = replay {
            let target = targets
                .into_iter()
                .find(|target| target.name == record.name && target.kind == record.kind)
                .ok_or_else(|| format!("E_TEST_REPLAY: unknown test {}", record.name))?;
            let result = self.replay_test(target, record)?;
            return Ok(TestReport {
                ok: result.ok,
                results: vec![result],
            });
        }
        let cache = cache.map(cache::Cache::new).transpose()?;
        let results = ordered_results(&targets, |target| match &cache {
            Some(cache) if target.kind != "benchmark" => cache.run(self, target, iterations),
            _ => self.run_test(target, iterations),
        })?;
        Ok(TestReport {
            ok: results.iter().all(|result| result.ok),
            results,
        })
    }

    fn replay_test(&self, target: &Target, record: &TestRecording) -> Answer<Outcome> {
        let function = if target.kind == "simulation" {
            self.entry(&target.name)?
        } else {
            target
                .function
                .as_ref()
                .ok_or("E_TEST_REPLAY: test has no execution plan")?
        };
        let args = record.arguments.clone();
        let run = Run {
            args: args.clone(),
            seed: record.seed,
            faults: record.faults.clone(),
            replay: None,
            sources: EffectSources::default(),
            trace: true,
        };
        let (result, _) = self.execute_inner(
            function,
            run,
            Some(&record.foreign_replay),
            super::Storage::default(),
        )?;
        let mut outcome = Outcome::new(target);
        outcome.checked(result);
        outcome.arguments = args;
        if outcome.ok {
            outcome.seed = Some(record.seed);
            outcome.faults.clone_from(&record.faults);
        }
        Ok(outcome)
    }

    fn run_test(&self, target: &Target, iterations: u32) -> Answer<Outcome> {
        let mut outcome = Outcome::new(target);
        if target.kind == "simulation" {
            let result = self.simulate(&target.name)?;
            outcome.ok = result.ok;
            outcome.tested = result.tested;
            outcome.first_failure = result.first_failure;
            return Ok(outcome);
        }
        if target.kind == "property" && target.cases.is_empty() {
            return Ok(outcome);
        }
        let function = target
            .function
            .as_ref()
            .ok_or("test has no execution plan")?;
        let generated = matches!(target.kind.as_str(), "fuzz" | "property");
        let count = match target.kind.as_str() {
            "benchmark" => iterations,
            _ if generated => {
                u32::try_from(target.cases.len()).map_err(|_| "too many generated test inputs")?
            }
            _ => 1,
        };
        if count == 0 {
            return Err("test has no inputs".into());
        }
        let start = (target.kind == "benchmark").then(Instant::now);
        for seed in 0..count {
            let args = if generated {
                let row = &target.cases[seed as usize];
                if row.len() != function.parameters.len() {
                    return Err("invalid generated test input arity".into());
                }
                row.iter()
                    .cloned()
                    .zip(&function.parameters)
                    .map(|(value, parameter)| case_argument(value, &parameter.layout))
                    .collect::<Answer<_>>()?
            } else {
                Vec::new()
            };
            let run = Run {
                args: args.clone(),
                seed,
                faults: FaultPlan::default(),
                replay: None,
                sources: EffectSources::default(),
                trace: true,
            };
            let result = self.execute(function, run)?;
            if target.kind == "property" && result.passed() {
                return Err(
                    "E_TEST_REPLAY: property did not reproduce its verification counterexample"
                        .into(),
                );
            }
            outcome.checked(result);
            if !outcome.ok {
                outcome.arguments = args;
                break;
            }
        }
        outcome.duration_ns =
            start.map(|start| start.elapsed().as_nanos().min(u64::MAX.into()) as u64);
        Ok(outcome)
    }
}

fn ordered_results(
    targets: &[&Target],
    run: impl Fn(&Target) -> Answer<Outcome> + Sync,
) -> Answer<Vec<Outcome>> {
    #[cfg(not(target_family = "wasm"))]
    {
        let workers = std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(4)
            .min(targets.len());
        if workers > 1 && targets.iter().all(|target| target.kind != "benchmark") {
            let threaded = std::thread::scope(|scope| {
                let mut tasks = Vec::with_capacity(workers);
                for batch in targets.chunks(targets.len().div_ceil(workers)) {
                    let run = &run;
                    tasks.push(std::thread::Builder::new().spawn_scoped(scope, move || {
                        batch
                            .iter()
                            .map(|target| run(target))
                            .collect::<Answer<Vec<_>>>()
                    })?);
                }
                Ok::<_, std::io::Error>(tasks.into_iter().try_fold(
                    Vec::new(),
                    |mut results, task| {
                        results.extend(task.join().map_err(|_| "test worker panicked")??);
                        Ok(results)
                    },
                ))
            });
            if let Ok(results) = threaded {
                return results;
            }
        }
    }
    targets.iter().map(|target| run(target)).collect()
}

impl Outcome {
    fn new(target: &Target) -> Self {
        Self {
            name: target.name.clone(),
            kind: target.kind.clone(),
            ok: true,
            tested: 0,
            duration_ns: None,
            arguments: Vec::new(),
            seed: None,
            faults: FaultPlan::default(),
            first_failure: None,
        }
    }

    fn checked(&mut self, result: Recording) {
        self.tested += 1;
        self.ok = result.passed();
        if !self.ok {
            self.first_failure = Some(result);
        }
    }
}

fn is_zero(tested: &u64) -> bool {
    *tested == 0
}

fn case_argument(mut raw: Json, layout: &Layout) -> Answer<Json> {
    if matches!(layout, Layout::Scalar(sort) if sort == "Int")
        && let Some(number) = raw
            .as_str()
            .and_then(|text| text.parse::<num_bigint::BigInt>().ok())
    {
        return serde_json::from_str(&number.to_string()).map_err(|error| error.to_string());
    }
    let constructor = match layout {
        Layout::Enum { variants } => raw
            .get("tag")
            .and_then(Json::as_str)
            .and_then(|tag| variants.get(tag)),
        _ => None,
    };
    if let Some(fields) = raw.get_mut("values").and_then(Json::as_array_mut) {
        for (index, field) in fields.iter_mut().enumerate() {
            let layout = match layout {
                Layout::Vector { item, .. } => Some(item.as_ref()),
                _ => constructor.and_then(|ctor| ctor.fields.get(index)),
            };
            let Some(layout) = layout else { break };
            *field = case_argument(field.take(), layout)?;
        }
    }
    Ok(raw)
}
