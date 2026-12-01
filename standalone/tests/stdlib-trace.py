from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
target, suffix = ("x86_64-windows", ".exe") if sys.platform == "win32" else ("x86_64-linux", ".elf")
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=150)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:1600])
    return json.loads(run.stdout) if run.stdout else None


def call(host, name, *args, options=(), trace=False, error=None):
    request = json.dumps({"function": name, "args": args, "trace": trace}).encode()
    return invoke(host, *options, request=request, error=error)


def tag(name, *values):
    return {"tag": name, "values": list(values)}


source = """module probe layer app;

private fn root(context: trace.Context) -> trace.Span effects {} {
  let active = trace.begin(context, trace.Parent.Root, "request", -4);
  return trace.finish(active, 1, trace.Status.Ok);
}

private fn child(context: trace.Context, label: String, status: trace.Status) -> trace.Span effects {}
  requires match (context) { SpanId(trace_id, span_id) => span_id != 2, };
{
  let active = trace.begin_child(context, 2, label, -3);
  return trace.finish(active, 0, status);
}

fn record(label: String, status: trace.Status) -> Bool effects { FileSystem } {
  let context = trace.Context.SpanId(9999999999999999999999, 1);
  let child_span = child(context, label, status);
  let parent_span = root(context);
  let first = trace_io.stage("trace", child_span);
  let second = trace_io.stage("trace", parent_span);
  return first == trace_io.Stage.Staged && second == trace_io.Stage.Staged && fs.commit("trace");
}
"""

reuse = """module reuse layer app;
fn main() -> trace.Span effects {} {
  let handle = trace.begin(trace.Context.SpanId(1, 1), trace.Parent.Root, "scope", 0);
  let first = trace.finish(handle, 1, trace.Status.Ok);
  return trace.finish(handle, 1, trace.Status.Error);
}
"""

guarded = """module guarded layer domain;
type Positive = Int where self > 0;
enum Exit { Failed, Done(Option<Positive>), Cancelled }
linear enum Open { Flag(Int) }
protocol Job {
  states { Open }
  initial Open via start;
  terminal { Open }
  finish finish: Open;
}
fn start(flag: Int) -> Open effects {} { return Open.Flag(flag); }
fn finish(job: Open, decision: Exit) -> Int effects {}
  requires match (job) { Flag(flag) => match (decision) {
  Failed => flag < 0,
  Done(option) => match (option) { Some(value) => value == flag, None => flag == 0, },
  Cancelled => false,
}, };
{ return match (job) { Flag(flag) => flag, }; }
"""

with tempfile.TemporaryDirectory(prefix="stdlib-trace-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["trace_io"],
        "layers": {"app": {"depends_on": ["stdlib", "stdlib_io"], "effects": ["FileSystem"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "trace.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    report = invoke(native, "protocols", project)["protocols"]
    assert "trace.SpanLifecycle" in report and report["trace.SpanLifecycle"]["finishes"] == {"trace.finish": "Open"}
    image = work / "trace.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)
    exe = work / f"trace{suffix}"
    preview3 = work / "trace.component.wasm"
    browser = work / "trace.wasm"
    for compiler, kind, output in (
        (native, target, exe), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    invalid_source = project / "reuse.amber"
    invalid_source.write_text(reuse, encoding="utf-8")
    invoke(native, "check", project, "--cache", cache, error=b"E_LINEAR_USED")
    invalid_source.unlink()
    protocol = work / "guarded.amber"
    protocol.write_text(guarded, encoding="utf-8")
    guard_proof = work / "guarded.proof"
    assert invoke(native, "certify", protocol, guard_proof)["proved"] > 0
    assert invoke(wasi, "audit", protocol, guard_proof)["certified"] > 0
    protocol.write_text(guarded.replace("None => flag == 0", "None => false"), encoding="utf-8")
    invoke(native, "certify", protocol, guard_proof, error=b"E_PROTOCOL_DISABLED")

    live = ([*native, "run-ir", image.as_posix()], [str(exe.resolve())],
            [wasmtime, "run", "--dir", ".", str(preview3.resolve())])
    browser_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    manifest = work / "files.json"
    manifest.write_text('{"trace":{"output":"spans.jsonl"}}', encoding="utf-8")
    output_file = work / "spans.jsonl"
    span_name = 'lookup "雪"\n😀'
    trace_id = 9999999999999999999999
    captured = None
    for host in live:
        run = call(host, "probe.record", span_name, "Error", options=("--files", manifest), trace=True)
        assert run["result"] is True
        lines = output_file.read_bytes().splitlines(keepends=True)
        assert [json.loads(line) for line in lines] == [
            {"trace_id": trace_id, "span_id": 2, "parent_id": 1, "name": span_name, "start": -3, "end": 0, "status": "error"},
            {"trace_id": trace_id, "span_id": 1, "parent_id": None, "name": "request", "start": -4, "end": 1, "status": "ok"},
        ]
        assert run["trace"] == [
            *({"call": "sim.file_stage", "arguments": ["trace", {"length": len(line), "sha256": sha256(line).hexdigest()}],
               "value": True} for line in lines),
            {"call": "sim.file_commit", "arguments": ["trace"], "value": True},
        ]
        assert captured is None or run == captured
        captured = run

    recording = work / "recording.json"
    recording.write_text(json.dumps(captured), encoding="utf-8")
    output_file.write_bytes(b"preserved by replay")
    for host in (*live, browser_host):
        ctx = tag("SpanId", 17, 5)
        assert call(host, "trace.child_context", ctx, 6) == tag("SpanId", 17, 6)
        call(host, "trace.child_context", ctx, 5, error=b"E_PRECONDITION")
        assert call(host, "trace.duration", tag("Completed", ctx, "Root", "request", -4, 1, "Ok")) == 5
        for invalid in (
            tag("Completed", ctx, "Root", "time reversed", 2, 1, "Ok"),
            tag("Completed", ctx, tag("ChildOf", 5), "self-parent", 1, 1, "Ok"),
            tag("Completed", ctx, "Root", {"bytes": "ff"}, 1, 1, "Ok"),
        ):
            assert call(host, "trace_io.encode_line", invalid) == "None"
        replay = ("--replay", recording)
        assert call(host, "probe.record", span_name, "Error", options=replay, trace=True) == captured
        call(host, "probe.record", span_name, "Cancelled", options=replay, error=b"E_REPLAY_FILES")
        assert output_file.read_bytes() == b"preserved by replay"

    print(f"verified {obligations} trace obligations, guarded protocol actions, span records and replay")
