import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=180)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:800])
    return json.loads(run.stdout) if run.stdout else None


def call(host, name, *args, files=None, replay=None, trace=False, error=None):
    options = ["--files", files] if files is not None else []
    if replay is not None:
        options.extend(["--replay", replay])
    request = json.dumps({"function": name, "args": args, "trace": trace}).encode()
    return invoke(host, *options, request=request, error=error)


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def bytes_value(value):
    try:
        return value.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": value.hex()}


source = """module probe layer app;

fn count(cursor: io.Reader, remaining: Int, seen: Int) -> Int effects {FileSystem}
  decreases remaining;
  requires remaining >= 0 && seen >= 0;
  ensures seen <= result && result <= seen + remaining;
{
  return if (remaining == 0) { seen }
  else {
    match (io.read(cursor, 1)) {
      Chunk(data, next) => count(next, remaining - 1, seen + 1),
      End => seen,
      Unavailable => seen,
    }
  };
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-files-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = project / "policy.json"
    policy.write_text(
        '{"layers":{"app":{"depends_on":["stdlib_io"],"effects":["FileSystem"]}},"stdlib":["fs"]}',
        encoding="utf-8",
    )
    probe = project / "probe.amber"
    probe.write_text(source, encoding="utf-8")
    certificate = work / "files.proof"
    cache = work / "cache"
    proved = invoke(native, "certify", project, certificate, "--cache", cache)["proved"]
    assert proved > 0 and invoke(wasi, "audit", project, certificate)["certified"] == proved

    exe = work / ("files.exe" if windows else "files")
    preview3 = work / "files.component.wasm"
    browser = work / "files.wasm"
    for compiler, target_name, output in (
        (native, target, exe),
        (wasi, "wasm32-wasip3", preview3),
        (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", target_name, "-o", output)

    manifest = work / "grants.json"
    manifest.write_text(json.dumps({
        "input": {"file": "input.bin"},
        "output": {"output": "output.bin"},
        "missing": {"file": "absent.bin"},
        "empty": {"text": ""},
    }), encoding="utf-8")
    payload = bytes.fromhex("00ff41c38280")
    (work / "input.bin").write_bytes(payload)
    destination = work / "output.bin"
    live = (
        [*native, "run", project.as_posix()],
        [str(exe.resolve())],
        [wasmtime, "run", "--dir", ".", str(preview3.resolve())],
    )
    replay_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    cursor = tag("Cursor", "input", 0)
    success = None
    scan = None
    for host in live:
        assert call(host, "io.reader", "input", 2) == tag("Cursor", "input", 2)
        assert call(host, "io.read", cursor, 2, files=manifest) == tag(
            "Chunk", bytes_value(payload[:2]), tag("Cursor", "input", 2)
        )
        assert call(host, "io.read", tag("Cursor", "input", len(payload)), 1, files=manifest) == "End"
        assert call(host, "io.read", tag("Cursor", "missing", 0), 1, files=manifest) == "Unavailable"
        call(host, "io.read", cursor, 0, files=manifest, error=b"E_PRECONDITION")
        assert call(host, "io.read_exact_at", "input", 1, 3, files=manifest) == tag(
            "Some", bytes_value(payload[1:4])
        )
        assert call(host, "io.read_exact_at", "input", 1, len(payload), files=manifest) == "None"
        assert call(host, "io.read_exact_at", "empty", 0, 0, files=manifest) == tag("Some", "")
        assert call(host, "io.read_exact_at", "missing", 0, 0, files=manifest) == "None"

        destination.write_bytes(b"previous")
        over = call(host, "fs.copy_bounded", "input", "output", 2, files=manifest, trace=True)
        assert over["result"] == "LimitExceeded"
        entry, = over["trace"]
        assert entry["call"] == "sim.file_read_at" and entry["arguments"] == ["input", 0, 3]
        assert entry["value"] == tag("Some", bytes_value(payload[:3]))
        assert destination.read_bytes() == b"previous"
        assert call(host, "fs.copy_bounded", "missing", "output", 10, files=manifest) == "SourceUnavailable"
        assert destination.read_bytes() == b"previous"
        assert call(host, "fs.copy_bounded", "input", "missing", 10, files=manifest) == "DestinationUnavailable"
        assert call(host, "fs.copy_bounded", "empty", "output", 0, files=manifest) == tag("Copied", 0)
        assert destination.read_bytes() == b""
        copied = call(host, "fs.copy_bounded", "input", "output", len(payload), files=manifest, trace=True)
        assert copied["result"] == tag("Copied", len(payload)) and destination.read_bytes() == payload
        assert [event["call"] for event in copied["trace"]] == ["sim.file_read_at", "sim.file_write"]
        assert success is None or copied == success
        success = copied

        counted = call(host, "probe.count", cursor, 20, 0, files=manifest, trace=True)
        assert counted["result"] == len(payload)
        assert [event["arguments"] for event in counted["trace"]] == [
            ["input", offset, 1] for offset in range(len(payload) + 1)
        ]
        assert scan is None or counted == scan
        scan = counted

    copy_trace = work / "copy.json"
    copy_trace.write_text(json.dumps(success), encoding="utf-8")
    scan_trace = work / "scan.json"
    scan_trace.write_text(json.dumps(scan), encoding="utf-8")
    destination.write_bytes(b"untouched by replay")
    for host in (*live, replay_host):
        assert call(host, "fs.copy_bounded", "input", "output", len(payload), replay=copy_trace, trace=True) == success
        assert call(host, "probe.count", cursor, 20, 0, replay=scan_trace, trace=True) == scan
        assert destination.read_bytes() == b"untouched by replay"

    probe.write_text(source.replace("count(next, remaining - 1,", "count(next, remaining,"), encoding="utf-8")
    for host in (native, wasi):
        invoke(host, "certify", project, work / "invalid.proof", error=b"E_MEASURE")
        invoke(host, "audit", project, certificate, error=b"E_CERTIFICATE_BINDING")

print(f"Binary file I/O and measured streaming agree across IR, AOT and replay ({proved} audited obligations).")
