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
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=180)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:1600])
    return json.loads(run.stdout) if run.stdout else None


def call(host, name, *args, options=(), trace=False, error=None):
    request = json.dumps({"function": name, "args": args, "trace": trace}).encode()
    return invoke(host, *options, request=request, error=error)


def event(time, level, target, message):
    return {"tag": "Record", "values": [time, level, target, message]}


records = (
    event(-12345678901234567890123456789, "Debug", 'app."network"', "雪😀\nnext\r\t\x00\\"),
    event(0, "Info", "", ""),
    event(1, "Warn", "app", "short"),
    event(2, "Error", "app", "failure"),
)
invalid_target = event(1, "Info", {"bytes": "ff"}, "valid")
invalid_message = event(1, "Info", "app", {"bytes": "c3"})
source = """module probe layer app;

fn publish(name: String, first: log.Event, second: log.Event) -> Bool effects { FileSystem } {
  let begun = fs.begin(name);
  return begun && publish_records(name, first, second);
}

private fn publish_records(name: String, first: log.Event, second: log.Event) -> Bool effects { FileSystem } {
  let first_status = log_io.stage(name, first);
  let second_status = log_io.stage(name, second);
  return if (first_status == log_io.Stage.Staged && second_status == log_io.Stage.Staged) {
    fs.commit(name)
  } else { cancel(name) };
}

private fn cancel(name: String) -> Bool effects { FileSystem }
  ensures !result;
{
  let _discarded = fs.discard(name);
  return false;
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-log-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "probe.amber").write_text(source, encoding="utf-8")
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["log_io"],
        "layers": {"app": {"depends_on": ["stdlib", "stdlib_io"], "effects": ["FileSystem"]}},
    }), encoding="utf-8")
    proof = work / "log.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0
    assert invoke(wasi, "audit", project, proof)["certified"] == obligations
    assert invoke(native, "lint", project, "--cache", cache, "--json")["ok"]
    image = work / "log.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)
    executable = work / f"log{suffix}"
    preview3 = work / "log.component.wasm"
    browser = work / "log.wasm"
    for compiler, kind, output in (
        (native, target, executable), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    native_ir = [*native, "run-ir", image.as_posix()]
    live_hosts = [native_ir, [str(executable.resolve())], [wasmtime, "run", "--dir", ".", str(preview3.resolve())]]
    browser_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    manifest = work / "files.json"
    manifest.write_text('{"logs":{"output":"events.jsonl"}}', encoding="utf-8")
    files = ("--files", manifest)
    output_file = work / "events.jsonl"
    captured = None

    for host in (*live_hosts, browser_host):
        lines = []
        for entry in records:
            result = call(host, "log.encode_line", entry)
            assert result["tag"] == "Some"
            line, = result["values"]
            assert line.endswith("\n") and line.count("\n") == 1 and "\r" not in line
            timestamp, level, name, message = entry["values"]
            assert json.loads(line) == {"timestamp": timestamp, "level": level.lower(), "target": name, "message": message}
            lines.append(line.encode())
        for invalid in (invalid_target, invalid_message):
            assert call(host, "log.encode_line", invalid) == "None"

        if host == browser_host:
            continue
        output_file.write_bytes(b"previous")
        rejected = call(host, "probe.publish", "logs", records[0], invalid_message, options=files, trace=True)
        assert rejected["result"] is False and output_file.read_bytes() == b"previous"
        assert [entry["call"] for entry in rejected["trace"]] == ["sim.file_begin", "sim.file_stage", "sim.file_discard"]
        invalid = call(host, "log_io.stage", "logs", invalid_target, options=files, trace=True)
        assert invalid["result"] == "InvalidText" and invalid["trace"] == []
        assert call(host, "log_io.stage", "missing", records[0], options=files) == "DestinationUnavailable"
        result = call(host, "probe.publish", "logs", *records[:2], options=files, trace=True)
        assert result["result"] is True and output_file.read_bytes() == b"".join(lines[:2])
        assert result["trace"] == [
            {"call": "sim.file_begin", "arguments": ["logs"], "value": True},
            *({"call": "sim.file_stage", "arguments": ["logs", {"length": len(line), "sha256": sha256(line).hexdigest()}],
               "value": True} for line in lines[:2]),
            {"call": "sim.file_commit", "arguments": ["logs"], "value": True},
        ]
        assert captured is None or result == captured
        captured = result

    trace_path = work / "trace.json"
    trace_path.write_text(json.dumps(captured), encoding="utf-8")
    output_file.write_bytes(b"preserved by replay")
    replay = ("--replay", trace_path)
    for host in (*live_hosts, browser_host):
        assert call(host, "probe.publish", "logs", *records[:2], options=replay, trace=True) == captured
        call(host, "probe.publish", "logs", records[2], records[1], options=replay, error=b"E_REPLAY_FILES")
        assert output_file.read_bytes() == b"preserved by replay"

    print(f"verified {obligations} proof obligations, JSON Lines encoding, staged writes and replay")
