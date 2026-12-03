use amber_machine_poc::{
    common::*,
    elf_component::{self, Format},
    evidence::{self, Decision, Input, Step},
    machine::{self, CodeRange, Diagnostic, DirectCall, Obligation, Program, Status},
    metrics::{BuildTiming, Sample, Span},
    native, up, wasm, workspace, workspace_test,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const LAYOUT_SCHEMA: &str = "amber-machine-layout-v1";
const PROOF_SCHEMA: &str = "amber-machine-proof-v2";
const REPLAY_SCHEMA: &str = "amber-machine-replay-v1";

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    schema: String,
    target: Target,
    entries: BTreeMap<Role, (usize, usize)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    format: Option<Format>,
    #[serde(default, skip_serializing_if = "Stage::is_p0")]
    stage: Stage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    machine: String,
    abi: String,
    loader: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cpu_features: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Expect {
    schema: String,
    package: String,
    add: String,
    copy: String,
    copy_max: usize,
    #[serde(default)]
    stage: Stage,
    #[serde(default)]
    up_span: Option<String>,
    #[serde(default)]
    up_commit: Option<String>,
    #[serde(default)]
    stream: Option<StreamPolicy>,
    startup_status: u64,
    test_corpus: String,
    targets: BTreeMap<Target, Profile>,
    #[serde(default)]
    component_loaders: BTreeMap<Format, String>,
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    workspace_tests: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamPolicy {
    requirements: String,
    init: String,
    step: String,
    reset: String,
    representation: String,
    operations: String,
    #[serde(default)]
    ffi_trace: Option<String>,
}

fn expect(bytes: &[u8]) -> Answer<Expect> {
    let lock: Expect = parse_json(bytes)?;
    let has_up = lock.stage != Stage::P0;
    let stream_valid = match (&lock.stream, lock.stage) {
        (Some(stream), Stage::P1Stream | Stage::P2Stream) => {
            stream.requirements == UP_REQUIREMENTS
                && stream.init == UP_INIT
                && stream.step == UP_STEP
                && stream.reset == UP_RESET
                && stream.representation == "up-le88-v1"
                && stream.operations.len() == 64
                && stream.operations.bytes().all(|b| b.is_ascii_hexdigit())
                && if lock.stage == Stage::P2Stream {
                    stream.ffi_trace.as_ref().is_some_and(|digest| {
                        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                } else {
                    stream.ffi_trace.is_none()
                }
        }
        (None, Stage::P0 | Stage::P1 | Stage::P2Parts) => true,
        _ => false,
    };
    require(
        lock.schema == "amber-machine-contract-set-v1"
            && lock.package == lock.stage.package()
            && lock.add == ADD
            && lock.copy == lock.stage.copy_contract()
            && lock.copy_max == lock.stage.capacity()
            && lock.up_span.as_deref() == has_up.then_some(SPAN)
            && lock.up_commit.as_deref() == has_up.then_some(COMMIT)
            && stream_valid
            && match (&lock.workspace, &lock.workspace_tests) {
                (Some(workspace), Some(plan)) => [workspace, plan].into_iter().all(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                }),
                (None, None) => true,
                _ => false,
            }
            && lock.startup_status == 1
            && lock.test_corpus.len() == 64
            && lock.test_corpus.bytes().all(|b| b.is_ascii_hexdigit())
            && if lock.workspace.is_some() {
                !lock.targets.is_empty()
            } else {
                lock.targets.len() == Target::ALL.len()
            },
        "expected contract IDs, bounds, package or target set differ from the supported policy",
    )?;
    let expected_loaders = if lock.stage == Stage::P2Stream {
        Format::ALL
            .into_iter()
            .map(|format| (format, format.loader().to_string()))
            .collect()
    } else {
        BTreeMap::new()
    };
    require(
        lock.component_loaders == expected_loaders,
        "component loader policy mismatch",
    )?;
    let profiles = machine_profiles(lock.stage);
    for (target, model, abi, loader) in profiles {
        let Some(profile) = lock.targets.get(&target) else {
            continue;
        };
        let features: &[&str] = if lock.stage.has_sse2() && target == Target::Native {
            &["sse2"]
        } else {
            &[]
        };
        require(
            profile.machine == model
                && profile.abi == abi
                && profile.loader == loader
                && profile.cpu_features == features,
            format!("unsupported or changed model, ABI, loader or CPU features for {target:?}"),
        )?;
    }
    Ok(lock)
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Scope {
    WholeProgram,
    Component,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Guarantees {
    scope: Scope,
    entries: BTreeMap<Role, CodeRange>,
    calls: Vec<DirectCall>,
    contracts: BTreeMap<Role, String>,
    representation: Option<String>,
    max_buffer: usize,
    external: Vec<String>,
    premises: Vec<String>,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    artifact: String,
    layout: String,
    expected_contract_set: String,
    model_release: String,
    #[serde(default, skip_serializing_if = "Stage::is_p0")]
    stage: Stage,
    target: Target,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    format: Option<Format>,
    profile: Profile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace: Option<String>,
    guarantees: Guarantees,
}

struct Candidate {
    layout: Layout,
    binding: Binding,
    program: Program,
}

fn candidate(artifact: &Path, layout_path: &Path, expected: &Path) -> Answer<Candidate> {
    let expected_bytes = read(expected)?;
    let lock = expect(&expected_bytes)?;
    let contents = read(artifact)?;
    let layout_bytes = read(layout_path)?;
    let layout: Layout = parse_json(&layout_bytes)?;
    require(
        layout.schema == LAYOUT_SCHEMA && layout.stage == lock.stage,
        "layout schema or stage differs from expected contract set",
    )?;
    require(
        layout.workspace == lock.workspace,
        "workspace lock differs from approved contract set",
    )?;
    let mut profile = lock
        .targets
        .get(&layout.target)
        .ok_or("target missing from expected lock")?
        .clone();
    let program = match (layout.target, layout.format) {
        (Target::Native, Some(format)) => {
            profile.loader = lock
                .component_loaders
                .get(&format)
                .ok_or("component format missing in trusted policy")?
                .clone();
            Program::Native(elf_component::inspect(
                &contents,
                &layout.entries,
                lock.stage,
                format,
            )?)
        }
        (Target::Native, None) => {
            Program::Native(native::inspect(&contents, &layout.entries, lock.stage)?)
        }
        (Target::Wasm, Some(_)) => {
            return Err("ELF component layout cannot be used for Wasm".into());
        }
        (Target::Wasm, None) => {
            require(
                layout.entries.is_empty(),
                "Wasm entry selection comes from its actual exports",
            )?;
            Program::Wasm(wasm::inspect(&contents, lock.stage)?)
        }
    };
    let model_release = digest(
        &[
            include_bytes!("common.rs").as_slice(),
            include_bytes!("workspace.rs").as_slice(),
            include_bytes!("source.rs").as_slice(),
            include_bytes!("workspace_test.rs").as_slice(),
            include_bytes!("machine.rs").as_slice(),
            include_bytes!("native.rs").as_slice(),
            include_bytes!("elf_component.rs").as_slice(),
            include_bytes!("native_stream.rs").as_slice(),
            include_bytes!("stream_proof.rs").as_slice(),
            include_bytes!("up.rs").as_slice(),
            include_bytes!("wasm.rs").as_slice(),
            include_bytes!("evidence.rs").as_slice(),
            include_bytes!("main.rs").as_slice(),
        ]
        .concat(),
    );
    let (entries, calls) = machine::region_map(&program);
    let whole =
        lock.stage == Stage::P0 && layout.target == Target::Native && layout.format.is_none();
    let mut premises = if lock.stage.has_stream() {
        vec![
            "valid-exclusive-disjoint-workspace-and-buffers".into(),
            "initialized-input".into(),
            "initialized-opaque-workspace-after-init".into(),
        ]
    } else {
        vec!["valid-disjoint-buffers".into(), "initialized-input".into()]
    };
    if layout.target == Target::Native {
        if entries.contains_key(&Role::Start) {
            premises.push("linux-entry-stack-and-exit-syscall".into());
        }
        if lock.stage.has_stream() {
            premises.push("sysv-amd64-aligned-entry-and-136-writable-stack-bytes".into());
        } else if entries.contains_key(&Role::UpCommit) {
            premises.push("sysv-amd64-aligned-entry-and-72-writable-stack-bytes".into());
        }
    } else {
        premises.push("linear-memory-offsets-and-disjoint-regions".into());
    }
    if layout.format == Some(Format::LinkedStatic) {
        premises.push("host-honors-calling-contract-and-component-mappings".into());
    }
    let guarantees = Guarantees {
        scope: if whole {
            Scope::WholeProgram
        } else {
            Scope::Component
        },
        contracts: entries
            .keys()
            .filter_map(|&role| role.contract(lock.stage).map(|id| (role, id.to_string())))
            .collect(),
        external: if entries.contains_key(&Role::Start) {
            vec!["linux.exit".into()]
        } else {
            vec![]
        },
        representation: lock
            .stream
            .as_ref()
            .map(|stream| stream.representation.clone()),
        max_buffer: lock.copy_max,
        premises,
        entries,
        calls,
    };
    let binding = Binding {
        artifact: digest(&contents),
        layout: digest(&layout_bytes),
        expected_contract_set: digest(&expected_bytes),
        model_release,
        stage: layout.stage,
        target: layout.target,
        format: layout.format,
        profile,
        workspace: layout.workspace.clone(),
        guarantees,
    };
    Ok(Candidate {
        layout,
        program,
        binding,
    })
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    schema: String,
    binding: Binding,
    generator: String,
    obligations: Vec<Step>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replay {
    schema: String,
    binding: Binding,
    diagnostic: Diagnostic,
    input: Option<Input>,
    fuel: usize,
}

#[derive(Debug, Serialize)]
struct Report {
    proof: Status,
    test: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    diagnostic: Option<Diagnostic>,
}

impl Report {
    fn success(proof: Status, test: &'static str, detail: Value) -> Self {
        Self {
            proof,
            test,
            detail: Some(detail),
            diagnostic: None,
        }
    }
    fn failure(diagnostic: Diagnostic) -> Self {
        Self {
            proof: diagnostic.status,
            test: "not_run",
            detail: None,
            diagnostic: Some(diagnostic),
        }
    }
}

fn build(input: &workspace::Loaded, target: Target) -> Answer<(Vec<u8>, Layout, BuildTiming)> {
    let package = &input.package;
    require(
        package.targets().any(|declared| declared == target),
        "build target was not declared by this workspace",
    )?;
    let (bytes, entries, timing) = match target {
        Target::Native => native::link(package)?,
        Target::Wasm => {
            let (bytes, timing) = wasm::link(package)?;
            (bytes, BTreeMap::new(), timing)
        }
    };
    Ok((
        bytes,
        Layout {
            schema: LAYOUT_SCHEMA.into(),
            target,
            entries,
            format: None,
            stage: package.stage,
            workspace: input.seal.clone(),
        },
        timing,
    ))
}

fn external_proof(
    generator: &Path,
    problems: &[Obligation],
    limit: Duration,
) -> Result<evidence::ProverResponse, Diagnostic> {
    if limit.is_zero() {
        return Err(Diagnostic::error(
            Status::Unknown,
            "generator-timeout",
            "proof generator has no time budget",
        ));
    }
    let failure = |error| Diagnostic::error(Status::Error, "external-generator", error);
    let input = serde_json::to_vec(problems).map_err(|e| failure(e.to_string()))?;
    if input.len() > MAX_WIRE {
        return Err(failure("proof request exceeds bound".into()));
    }
    let mut child = Command::new(generator)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| failure(format!("cannot start generator: {e}")))?;
    let start = Instant::now();
    let mut writer = child.stdin.take().expect("piped stdin");
    let reader = child.stdout.take().expect("piped stdout");
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = writer.write_all(&input);
    });
    thread::spawn(move || {
        let mut output = Vec::new();
        let result = reader
            .take(MAX_WIRE as u64 + 1)
            .read_to_end(&mut output)
            .map(|_| output);
        let _ = send.send(result);
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(status)) => return Err(failure(format!("generator exited with {status}"))),
            Ok(None) if start.elapsed() < limit => thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Diagnostic::error(
                    Status::Unknown,
                    "generator-timeout",
                    "proof generator timed out",
                ));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failure(error.to_string()));
            }
        }
    }
    let bytes = receive
        .recv_timeout(limit.saturating_sub(start.elapsed()))
        .map_err(|_| {
            Diagnostic::error(
                Status::Unknown,
                "generator-timeout",
                "proof output did not close in time",
            )
        })?
        .map_err(|e| failure(e.to_string()))?;
    if bytes.len() > MAX_WIRE {
        return Err(failure("proof output exceeds bound".into()));
    }
    parse_json(&bytes).map_err(failure)
}

fn suffix(path: &Path, extension: &str) -> PathBuf {
    let mut text = path.as_os_str().to_os_string();
    text.push(extension);
    PathBuf::from(text)
}

fn record(
    c: &Candidate,
    output: &Path,
    diagnostic: Diagnostic,
    input: Option<Input>,
    fuel: usize,
) -> Answer<Report> {
    let report = Replay {
        schema: REPLAY_SCHEMA.into(),
        binding: c.binding.clone(),
        diagnostic: diagnostic.clone(),
        input,
        fuel,
    };
    let path = suffix(output, ".replay.json");
    write_json(&path, &report)?;
    let mut result = Report::failure(diagnostic);
    result.detail = Some(json!({"replay":path}));
    Ok(result)
}

fn verify(
    c: &Candidate,
    generator: &Path,
    output: &Path,
    fuel: usize,
    timeout: Duration,
    decode: Sample,
) -> Answer<Report> {
    let generating = Span::start();
    let problems = match c.program.derive(fuel) {
        Ok(p) => p,
        Err(d) => {
            let input = if d.status == Status::Refuted {
                match d.entry {
                    Some(Role::Copy) => d.length.map(|len| Input::Copy {
                        len,
                        source: vec![0; c.program.capacity()],
                        prior_output: vec![0; c.program.capacity()],
                    }),
                    Some(role @ (Role::UpSpan | Role::UpCommit)) => d.length.map(|len| Input::Up {
                        len,
                        filtered: vec![0; CAP],
                        previous: vec![0; CAP],
                        prior_output: vec![0; CAP],
                        commit: role == Role::UpCommit,
                    }),
                    Some(Role::Start) => Some(Input::ProcessEntry),
                    _ => None,
                }
            } else {
                None
            };
            if d.status == Status::Refuted {
                return record(c, output, d, input, fuel);
            }
            return Ok(Report::failure(d));
        }
    };
    let vc = generating.finish();
    let generator =
        fs::canonicalize(generator).map_err(|e| format!("invalid proof generator: {e}"))?;
    let generator_hash = digest(&fs::read(&generator).map_err(|e| e.to_string())?);
    let proving = Span::start();
    let response = match external_proof(&generator, &problems, timeout) {
        Ok(decision) => decision,
        Err(diagnostic) => return Ok(Report::failure(diagnostic)),
    };
    let proof_exchange = proving.finish();
    match response.decision {
        Decision::Evidence { steps } => {
            let checking = Span::start();
            evidence::check(&problems, &steps)?;
            let proof_check = checking.finish();
            write_json(
                output,
                &Evidence {
                    schema: PROOF_SCHEMA.into(),
                    binding: c.binding.clone(),
                    generator: generator_hash,
                    obligations: steps,
                },
            )?;
            Ok(Report::success(
                Status::Verified,
                "not_run",
                json!({"obligations":problems.len(),"binding":c.binding,"vc_ms":vc.milliseconds,
                "proof_ms":proof_exchange.milliseconds, "cache_hit":false, "phases":{
                    "decode":decode, "vc":vc, "proof_exchange":proof_exchange,
                    "proof_generator":response.generator, "proof_check":proof_check
                }}),
            ))
        }
        Decision::Counterexample { obligation, input } => {
            let error = evidence::counterexample(&problems, &obligation, &input)?;
            record(c, output, error, Some(input), fuel)
        }
    }
}

fn audit(c: &Candidate, proof: &Path) -> Answer<usize> {
    let proof: Evidence = parse_json(&read(proof)?)?;
    require(
        proof.schema == PROOF_SCHEMA && proof.binding == c.binding,
        "proof binding does not match the artifact, layout, contract set or model",
    )?;
    require(
        proof.generator.len() == 64 && proof.generator.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid generator provenance",
    )?;
    let obligations = c.program.derive(FUEL).map_err(|d| d.message)?;
    evidence::check(&obligations, &proof.obligations)?;
    Ok(obligations.len())
}

fn replay(c: &Candidate, record: &Path) -> Answer<Report> {
    let record: Replay = parse_json(&read(record)?)?;
    require(
        record.schema == REPLAY_SCHEMA
            && record.binding == c.binding
            && record.fuel <= FUEL
            && record.diagnostic.status == Status::Refuted,
        "invalid or stale counterexample binding",
    )?;
    let reproduced = match c.program.derive(record.fuel) {
        Ok(problems) => evidence::counterexample(
            &problems,
            &record.diagnostic.obligation,
            record.input.as_ref().ok_or("missing witness input")?,
        )?,
        Err(actual) => actual,
    };
    require(
        reproduced == record.diagnostic,
        "counterexample did not reproduce",
    )?;
    Ok(Report {
        proof: Status::Refuted,
        test: "not_run",
        detail: Some(json!({"model_replayed":true, "input":record.input})),
        diagnostic: None,
    })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema: String,
    artifact: String,
    layout: String,
    expected_contract_set: String,
    target: Target,
    runner: String,
    environment: String,
    corpus: String,
    test: String,
    cases: usize,
    #[serde(default)]
    stream: Option<StreamReceipt>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamReceipt {
    model_release: String,
    operations: String,
    trace: String,
    entries: Vec<Role>,
}

fn stream_receipt(
    file: &Path,
    tag: &str,
    receipt: &Receipt,
    model_release: &str,
    operations: &str,
) -> Answer<String> {
    let stream = receipt
        .stream
        .as_ref()
        .ok_or("missing stream receipt metadata")?;
    let trace = read(&suffix(file, &format!(".{tag}.trace.json")))?;
    let trace_digest = digest(&trace);
    let rows: Value = parse_json(&trace)?;
    require(
        stream.model_release == model_release
            && stream.operations == operations
            && stream.trace == trace_digest
            && stream.entries
                == [
                    Role::UpRequirements,
                    Role::UpInit,
                    Role::UpStep,
                    Role::UpReset,
                ]
            && rows
                .get("observations")
                .and_then(Value::as_array)
                .is_some_and(|list| list.len() == receipt.cases),
        format!("stream receipt or trace mismatch for {tag}"),
    )?;
    Ok(trace_digest)
}

fn artifact_filename(stage: Stage, target: Target) -> &'static str {
    match (stage, target) {
        (Stage::P1Stream | Stage::P2Stream, Target::Native) => "up-stream.elf",
        (Stage::P1Stream | Stage::P2Stream, Target::Wasm) => "up-stream.wasm",
        _ => target.filename(),
    }
}

fn gate(directory: &Path, expected: &Path, corpus: &Path) -> Answer<Report> {
    let policy = expect(&read(expected)?)?;
    require(
        matches!(policy.stage, Stage::P0 | Stage::P1Stream | Stage::P2Stream),
        "release requires verified stream entry points and execution receipts",
    )?;
    let corpus_digest = digest(&read(corpus)?);
    require(
        corpus_digest == policy.test_corpus,
        "test corpus differs from the independently approved contract set",
    )?;
    let operations = if let Some(policy) = &policy.stream {
        let bytes = read(&directory.join("oracle-operations.json"))?;
        require(
            digest(&bytes) == policy.operations,
            "stream operation sequence differs from approved lock",
        )?;
        let rows: Vec<up::Operation> = parse_json(&bytes)?;
        require(!rows.is_empty(), "empty stream operation corpus")?;
        Some((rows.len(), policy.operations.as_str()))
    } else {
        None
    };
    let mut targets = BTreeMap::new();
    for target in policy.targets.keys().copied() {
        let file = directory.join(artifact_filename(policy.stage, target));
        let c = candidate(&file, &suffix(&file, ".layout.json"), expected)?;
        require(
            c.layout.target == target && c.layout.format.is_none(),
            "artifact target or format does not match release entry",
        )?;
        let count = audit(&c, &suffix(&file, ".proof.json"))?;
        let mut model_trace = None;
        for (tag, runner) in [
            ("model", "amber-model"),
            (
                "engine",
                if target == Target::Native {
                    "linux-x86-64"
                } else {
                    "node-webassembly"
                },
            ),
        ] {
            let receipt: Receipt = parse_json(&read(&suffix(&file, &format!(".{tag}.json")))?)?;
            require(
                receipt.schema == "amber-machine-test-v1"
                    && receipt.artifact == c.binding.artifact
                    && receipt.layout == c.binding.layout
                    && receipt.expected_contract_set == c.binding.expected_contract_set
                    && receipt.target == target
                    && receipt.runner == runner
                    && receipt.corpus == corpus_digest
                    && receipt.test == "passed"
                    && operations.map_or(
                        receipt.cases >= 23 && receipt.stream.is_none(),
                        |(count, _)| receipt.cases == count,
                    )
                    && !receipt.environment.is_empty(),
                format!("missing, mismatched or unsuccessful {runner} receipt"),
            )?;
            if let Some((_, operations)) = operations {
                let trace =
                    stream_receipt(&file, tag, &receipt, &c.binding.model_release, operations)?;
                if tag == "model" {
                    model_trace = Some(trace);
                } else {
                    require(
                        model_trace.as_deref() == Some(&trace),
                        "model and engine traces differ",
                    )?;
                }
            }
        }
        targets.insert(target, json!({"binding":c.binding,"obligations":count}));
    }
    if let (Some(seal), Some(plan)) = (&policy.workspace, &policy.workspace_tests) {
        gate_workspace_tests(
            directory,
            expected,
            policy.stage,
            &policy.targets,
            seal,
            plan,
        )?;
    }
    if policy.stage == Stage::P2Stream {
        let (cases, operations) = operations.ok_or("P2 release requires approved operations")?;
        let digest = policy
            .stream
            .as_ref()
            .and_then(|stream| stream.ffi_trace.as_deref())
            .ok_or("P2 release requires an approved C ABI trace")?;
        let info = gate_ffi(directory, expected, cases, operations, digest)?;
        return Ok(Report::success(
            Status::Verified,
            "passed",
            json!({"targets": targets, "ffi": info}),
        ));
    }
    Ok(Report::success(Status::Verified, "passed", json!(targets)))
}

fn gate_workspace_tests(
    directory: &Path,
    lock: &Path,
    stage: Stage,
    targets: &BTreeMap<Target, Profile>,
    workspace: &str,
    plan: &str,
) -> Answer<()> {
    let expected = digest(&read(lock)?);
    let mut model = None;
    for kind in ["model", "engine"] {
        let path = directory.join(format!("workspace-tests.{kind}.json"));
        let result: WorkspaceTests = parse_json(&read(&path)?)?;
        require(
            result.schema == format!("amber-workspace-{kind}-tests-v1")
                && result.workspace == workspace
                && result.plan == plan
                && result.expected_contract_set == expected
                && result.targets.len() == targets.len(),
            format!("missing or stale workspace {kind} receipts"),
        )?;
        for target in targets.keys().copied() {
            let row = result
                .targets
                .get(&target)
                .ok_or("missing workspace test target")?;
            let file = directory.join(artifact_filename(stage, target));
            let proof = suffix(&file, ".proof.json");
            require(
                row.artifact == digest(&read(&file)?)
                    && row.proof == digest(&read(&proof)?)
                    && !row.cases.is_empty()
                    && row.cases.values().all(|count| *count > 0)
                    && !row.environment.is_empty()
                    && row.runner
                        == if kind == "model" {
                            "amber-model"
                        } else {
                            match target {
                                Target::Native => "linux-x86-64",
                                Target::Wasm => "node-webassembly",
                            }
                        },
                format!("missing or mismatched workspace {kind} test record"),
            )?;
        }
        if let Some(model) = &model {
            require(
                model
                    == &result
                        .targets
                        .iter()
                        .map(|(target, row)| (*target, row.cases.clone()))
                        .collect::<BTreeMap<_, _>>(),
                "workspace execution cases differ from the model test plan",
            )?;
        } else {
            model = Some(
                result
                    .targets
                    .into_iter()
                    .map(|(target, row)| (target, row.cases))
                    .collect::<BTreeMap<_, _>>(),
            );
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FfiReceipt {
    schema: String,
    artifact: String,
    proof: String,
    expected_contract_set: String,
    operations: String,
    trace: String,
    runner: String,
    environment: String,
    cases: usize,
    test: String,
    runner_ms: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeComponentReceipt {
    schema: String,
    artifact: String,
    proof: String,
    trace: String,
    operations: String,
    runner: String,
    environment: String,
    cases: usize,
    test: String,
}

fn check_native_component(
    file: &Path,
    c: &Candidate,
    proof: &str,
    cases: usize,
    operations: &str,
    public_trace: &str,
) -> Answer<()> {
    let result: NativeComponentReceipt = parse_json(&read(&suffix(file, ".native.json"))?)?;
    let bytes = read(&suffix(file, ".native.trace.json"))?;
    let trace: Value = parse_json(&bytes)?;
    let rows = trace
        .get("observations")
        .and_then(Value::as_array)
        .ok_or("missing component traces")?;
    require(
        result.schema == "amber-native-component-receipt-v1"
            && result.artifact == c.binding.artifact
            && result.proof == proof
            && result.trace == digest(&bytes)
            && result.operations == operations
            && result.runner == "linux-x86-64"
            && !result.environment.is_empty()
            && result.test == "passed"
            && result.cases == cases
            && rows.len() == cases,
        "missing or mismatched native shared component receipt",
    )?;
    let layout = ((up::WORKSPACE_ALIGNMENT as u32) << 16) | up::WORKSPACE_SIZE as u32;
    require(
        trace["workspace_size"] == up::WORKSPACE_SIZE
            && trace["workspace_alignment"] == up::WORKSPACE_ALIGNMENT,
        "native shared component reported a different workspace ABI",
    )?;
    let mut wire = layout.to_le_bytes().to_vec();
    for row in rows {
        let statuses = ["ok", "need_input", "need_output", "done", "error"];
        let errors = [
            "invalid_state",
            "invalid_argument",
            "truncated_row",
            "limit_reached",
        ];
        let status = statuses
            .iter()
            .position(|&value| row["status"] == value)
            .ok_or("invalid component status")?;
        let error = if row["error"].is_null() {
            0
        } else {
            errors
                .iter()
                .position(|&value| row["error"] == value)
                .ok_or("invalid component error")?
                + 1
        };
        let consumed = row["consumed"]
            .as_u64()
            .filter(|n| *n <= CAP as u64)
            .ok_or("invalid component consumed")?;
        let written = row["written"]
            .as_u64()
            .filter(|n| *n <= CAP as u64)
            .ok_or("invalid component written")?;
        wire.extend(
            (status as u32 | (error as u32) << 4 | (consumed as u32) << 8 | (written as u32) << 16)
                .to_le_bytes(),
        );
        if let Some(output) = row.get("output") {
            let output: Vec<u8> =
                serde_json::from_value(output.clone()).map_err(|e| e.to_string())?;
            wire.extend(output);
        }
    }
    require(
        digest(&wire) == public_trace,
        "native shared component disagrees with the approved public FFI trace",
    )
}

fn gate_ffi(
    directory: &Path,
    lock: &Path,
    cases: usize,
    operations: &str,
    trace: &str,
) -> Answer<Value> {
    let mut verified = BTreeMap::new();
    for (basename, format, runners) in [
        (
            "libamber_up.so",
            Format::Shared,
            &["cpp", "go", "python"][..],
        ),
        ("libamber_up.a", Format::Static, &[][..]),
        ("static-client", Format::LinkedStatic, &["static-link"][..]),
    ] {
        let file = directory.join(basename);
        let proof = suffix(&file, ".proof.json");
        let c = candidate(&file, &suffix(&file, ".layout.json"), lock)?;
        require(
            c.layout.format == Some(format),
            "incorrect FFI release artifact format",
        )?;
        let count = audit(&c, &proof)?;
        let proof_digest = digest(&read(&proof)?);
        if format == Format::Shared {
            check_native_component(&file, &c, &proof_digest, cases, operations, trace)?;
        }
        for runner in runners {
            let result: FfiReceipt =
                parse_json(&read(&suffix(&file, &format!(".{runner}.json")))?)?;
            let actual_trace = read(&suffix(&file, &format!(".{runner}.trace")))?;
            require(
                result.schema == "amber-ffi-receipt-v1"
                    && result.artifact == c.binding.artifact
                    && result.proof == proof_digest
                    && result.expected_contract_set == c.binding.expected_contract_set
                    && result.operations == operations
                    && result.trace == trace
                    && digest(&actual_trace) == trace
                    && result.runner == *runner
                    && result.cases == cases
                    && result.test == "passed"
                    && !result.environment.is_empty()
                    && result.runner_ms.is_finite()
                    && result.runner_ms >= 0.0,
                format!("missing, mismatched or unsuccessful {runner} FFI receipt"),
            )?;
        }
        verified.insert(
            basename,
            json!({"binding":c.binding, "obligations":count, "runners":runners}),
        );
    }
    Ok(json!(verified))
}

fn model(c: &Candidate, path: &Path) -> Answer<Report> {
    let case: Input = parse_json(&read(path)?)?;
    let capacity = c.program.capacity();
    let shape = |len, buffers: &[&[u8]]| {
        require(
            len <= capacity && buffers.iter().all(|buffer| buffer.len() == capacity),
            "input buffers or length exceed the model contract",
        )
    };
    let actual = match case {
        Input::Add { a, b } => c
            .program
            .model_add(a, b)
            .map(|result| json!({"value":result.to_string()})),
        Input::Copy {
            len,
            source,
            prior_output,
        } => {
            shape(len, &[&source, &prior_output])?;
            c.program
                .model_copy(len, &source, &prior_output)
                .map(|result| json!({"output":result}))
        }
        Input::Up {
            len,
            filtered,
            previous,
            prior_output,
            commit,
        } => {
            require(
                c.layout.stage != Stage::P0,
                "Up model requires the P1 profile",
            )?;
            shape(len, &[&filtered, &previous, &prior_output])?;
            let role = if commit { Role::UpCommit } else { Role::UpSpan };
            c.program
                .model_up(role, len, &filtered, &previous, &prior_output)
                .map(|(output, previous)| json!({"output":output, "previous":previous}))
        }
        Input::ProcessEntry => {
            return Err("model entry fixture is checked through the exit-status obligation".into());
        }
    };
    match actual {
        Ok(value) => Ok(Report::success(Status::Unknown, "not_run", value)),
        Err(failure) => Ok(Report::failure(failure)),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceTests {
    schema: String,
    workspace: String,
    plan: String,
    expected_contract_set: String,
    targets: BTreeMap<Target, WorkspaceTargetTests>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceTargetTests {
    artifact: String,
    proof: String,
    runner: String,
    environment: String,
    cases: BTreeMap<String, usize>,
}

fn model_workspace_tests(manifest: &Path, directory: &Path, lock: &Path) -> Answer<Report> {
    let loaded = workspace::load(manifest)?;
    let seal = loaded
        .seal
        .as_ref()
        .ok_or("test requires a local workspace")?;
    require(
        !loaded.tests.is_empty(),
        "workspace has no test declarations",
    )?;
    let expected_lock = digest(&read(lock)?);
    let mut targets = BTreeMap::new();
    for target in loaded.package.targets() {
        let artifact = directory.join(artifact_filename(loaded.package.stage, target));
        let proof = suffix(&artifact, ".proof.json");
        let c = candidate(&artifact, &suffix(&artifact, ".layout.json"), lock)?;
        require(
            c.layout.workspace.as_ref() == Some(seal)
                && c.layout.target == target
                && c.layout.format.is_none(),
            "test artifact was not built from this workspace lock and target",
        )?;
        audit(&c, &proof)?;
        let mut cases = BTreeMap::new();
        for test in &loaded.tests {
            let count = workspace_test::run(&c.program, test, &loaded.corpus(test)?)?;
            cases.insert(test.name.clone(), count);
        }
        targets.insert(
            target,
            WorkspaceTargetTests {
                artifact: c.binding.artifact,
                proof: digest(&read(&proof)?),
                runner: "amber-model".into(),
                environment: format!("{} {}", env::consts::OS, env::consts::ARCH),
                cases,
            },
        );
    }
    let plan = digest(&serde_json::to_vec(&loaded.tests).map_err(|e| e.to_string())?);
    let policy = expect(&read(lock)?)?;
    require(
        policy.workspace_tests.as_deref() == Some(&plan),
        "workspace test plan is not approved in the contract set",
    )?;
    let receipt = WorkspaceTests {
        schema: "amber-workspace-model-tests-v1".into(),
        workspace: seal.clone(),
        plan,
        expected_contract_set: expected_lock,
        targets,
    };
    write_json(&directory.join("workspace-tests.model.json"), &receipt)?;
    let report = serde_json::to_value(receipt).map_err(|e| e.to_string())?;
    Ok(Report::success(Status::Verified, "passed", report))
}

fn run(args: &[String]) -> Answer<Report> {
    let path = |s: &str| PathBuf::from(s);
    match args {
        [mode, file] if mode == "oracle-up" => {
            let operations = parse_json(&read(Path::new(file))?)?;
            let trace = serde_json::to_value(up::trace(operations)?).map_err(|error| error.to_string())?;
            Ok(Report::success(Status::Unknown, "not_run", trace))
        }
        [mode, file] if mode == "lock" => {
            let manifest = path(file);
            let seal = workspace::lock(&manifest)?;
            Ok(Report::success(Status::Unknown, "not_run",
                json!({"workspace": seal, "file": workspace::lock_path(&manifest)})))
        }
        [mode, file] if mode == "test-plan" => {
            let input = workspace::load(&path(file))?;
            require(input.seal.is_some(), "test-plan requires a local workspace")?;
            Ok(Report::success(Status::Unknown, "not_run", json!({"workspace": input.seal, "tests": input.tests})))
        }
        [mode, file, directory, lock] if mode == "test" => model_workspace_tests(&path(file), &path(directory), &path(lock)),
        [mode, ..] if mode == "get" => Ok(Report::failure(Diagnostic::error(Status::Unsupported,
            "network-package", "network package retrieval is outside the local workspace profile"))),
        [mode, file] if mode == "check" => {
            let parsing = Span::start();
            let package = workspace::load(Path::new(file))?;
            let parse = parsing.finish();
            let mut targets = BTreeMap::new();
            for target in package.package.targets() {
                let (bytes, layout, build) = build(&package, target)?;
                let checking = Span::start();
                match target {
                    Target::Native => { native::inspect(&bytes, &layout.entries, layout.stage)?; }
                    Target::Wasm => { wasm::inspect(&bytes, layout.stage)?; }
                }
                targets.insert(target, json!({"build":build,"check":checking.finish()}));
            }
            Ok(Report::success(Status::Unknown, "not_run", json!({"checked":true, "workspace":package.seal, "tests":package.tests,
                "phases":{"parse":parse,"targets":targets}})))
        }
        [mode, file, target, output] if mode == "build" => {
            let parsing = Span::start();
            let package = workspace::load(Path::new(file))?;
            let target = Target::parse(target)?;
            let parse = parsing.finish();
            let (bytes, layout, timing) = build(&package, target)?;
            let output = path(output);
            fs::write(&output, &bytes).map_err(|e| e.to_string())?;
            #[cfg(unix)]
            if target == Target::Native {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&output, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
            }
            write_json(&suffix(&output, ".layout.json"), &layout)?;
            Ok(Report::success(Status::Unknown, "not_run", json!({
                "size":bytes.len(),"artifact":digest(&bytes), "parse_ms":parse.milliseconds,
                "encode_link_ms":timing.encode.milliseconds+timing.link.milliseconds,
                "phases":{"parse":parse,"encode":timing.encode,"link":timing.link}})))
        }
        [mode, source_path, kind, output] if mode == "build-lib" => {
            let parsing = Span::start();
            let format = Format::parse(kind)?;
            let input = workspace::load(&path(source_path))?;
            input.require_c_exports()?;
            require(input.package.targets().any(|target| target == Target::Native), "C library requires a declared native target")?;
            let package = input.package;
            let parse = parsing.finish();
            let (bytes, entries, timing) = elf_component::link(&package, format)?;
            let output = path(output);
            let layout = Layout {
                schema: LAYOUT_SCHEMA.into(), target: Target::Native, stage: package.stage,
                entries, format: Some(format), workspace: input.seal,
            };
            fs::write(&output, &bytes).map_err(|e| e.to_string())?;
            write_json(&suffix(&output, ".layout.json"), &layout)?;
            Ok(Report::success(Status::Unknown, "not_run", json!({
                "artifact": digest(&bytes), "size": bytes.len(), "format": format,
                "phases":{"parse":parse,"encode":timing.encode,"link":timing.link}
            })))
        }
        [mode, host, archive, archive_layout, lock, output] if mode == "attach-static" => {
            let archive = candidate(&path(archive), &path(archive_layout), &path(lock))?;
            require(archive.layout.format == Some(Format::Static), "attach-static requires a static archive layout")?;
            let bytes = read(&path(host))?;
            let entries = elf_component::attach_static(&bytes, &archive.layout.entries, archive.layout.stage)?;
            write_json(&path(output), &Layout {
                schema: LAYOUT_SCHEMA.into(), target: Target::Native, stage: archive.layout.stage,
                entries, format: Some(Format::LinkedStatic), workspace: archive.layout.workspace,
            })?;
            Ok(Report::success(Status::Unknown, "not_run", json!({"artifact": digest(&bytes), "format":"linked_static"})))
        }
        [mode, file, layout, lock, generator, proof, options @ ..] if mode == "verify" => {
            let mut fuel = FUEL;
            let mut millis = 10_000;
            let mut reuse = false;
            for option in options.chunks(2) {
                match option {
                    [flag, value] if flag == "--fuel" => fuel = value.parse::<usize>().map_err(|_| "invalid fuel")?,
                    [flag, value] if flag == "--timeout-ms" => millis = value.parse::<u64>().map_err(|_| "invalid timeout")?,
                    [flag, value] if flag == "--reuse" => reuse = value.parse::<bool>().map_err(|_| "invalid reuse option")?,
                    _ => return Err("unknown verify option".into()),
                }
            }
            require(fuel <= FUEL && millis <= 60_000, "verification resource limit exceeds the supported maximum")?;
            let decoding = Span::start();
            let c = match candidate(&path(file), &path(layout), &path(lock)) {
                Ok(c) => c,
                Err(error) => return Ok(Report::failure(Diagnostic::error(Status::Unsupported, "artifact-profile", error))),
            };
            let decode = decoding.finish();
            if reuse {
                require(fuel == FUEL, "proof reuse requires the full verification profile")?;
                let checking = Span::start();
                if let Ok(obligations) = audit(&c, &path(proof)) {
                    return Ok(Report::success(Status::Verified, "not_run", json!({
                        "obligations": obligations, "binding": c.binding, "cache_hit": true,
                        "phases": {"decode":decode, "audit":checking.finish()}
                    })));
                }
            }
            verify(&c, &path(generator), &path(proof), fuel, Duration::from_millis(millis), decode)
        }
        [mode, file, layout, lock, proof] if mode == "audit" => {
            let decoding = Span::start();
            let c = candidate(&path(file), &path(layout), &path(lock))?;
            let decode = decoding.finish();
            let checking = Span::start();
            let obligations = audit(&c, &path(proof))?;
            let audit = checking.finish();
            Ok(Report::success(Status::Verified, "not_run", json!({"obligations":obligations,
                "binding":c.binding,"audit_ms":decode.milliseconds+audit.milliseconds,
                "phases":{"decode":decode,"audit":audit}})))
        }
        [mode, file, layout, lock, input] if mode == "model-up" => {
            let c = candidate(&path(file), &path(layout), &path(lock))?;
            require(c.layout.stage.has_stream(), "model-up requires a stream artifact")?;
            let operations = parse_json(&read(&path(input))?)?;
            Ok(Report::success(Status::Unknown, "not_run", c.program.model_stream(operations)?))
        }
        [mode, file, layout, lock, input] if mode == "model" => {
            model(&candidate(&path(file), &path(layout), &path(lock))?, &path(input))
        }
        [mode, file, layout, lock, input] if mode == "replay" => {
            replay(&candidate(&path(file), &path(layout), &path(lock))?, &path(input))
        }
        [mode, directory, lock, corpus] if mode == "gate" => gate(&path(directory), &path(lock), &path(corpus)),
        _ => Err("usage: lock WORKSPACE | test-plan WORKSPACE | test WORKSPACE ARTIFACT_DIR LOCK | oracle-up OPERATIONS | check SOURCE | build SOURCE TARGET OUTPUT | build-lib SOURCE shared|static OUTPUT | attach-static HOST ARCHIVE ARCHIVE_LAYOUT LOCK OUTPUT_LAYOUT | verify ARTIFACT LAYOUT LOCK GENERATOR PROOF [--fuel N] [--timeout-ms N] [--reuse true|false] | audit ARTIFACT LAYOUT LOCK PROOF | model ARTIFACT LAYOUT LOCK INPUT | model-up ARTIFACT LAYOUT LOCK OPERATIONS | replay ARTIFACT LAYOUT LOCK RECORD | gate ARTIFACT_DIR LOCK CORPUS".into()),
    }
}

fn main() {
    let options: Vec<String> = env::args().skip(1).collect();
    let report = run(&options).unwrap_or_else(|error| {
        Report::failure(Diagnostic::error(Status::Error, "command", error))
    });
    println!(
        "{}",
        serde_json::to_string(&report).expect("serializable report")
    );
    if report.diagnostic.is_some() {
        std::process::exit(1);
    }
}
