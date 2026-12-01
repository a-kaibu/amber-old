from hashlib import file_digest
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

fn preserve_pending(destination: String) -> Bool effects {FileSystem} {
  let staged = fs.stage(destination, "pending");
  let attempted = fs.copy_stream("input", destination, 20, 2);
  let published = fs.commit(destination);
  return staged && published && match (attempted) {
    DestinationUnavailable => true,
    Copied(count) => false,
    LimitExceeded => false,
    SourceUnavailable => false,
  };
}

fn observe_clock() -> Int effects {Clock} {
  return sim.now();
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-files-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = project / "policy.json"
    policy.write_text(
        '{"layers":{"app":{"depends_on":["stdlib_io"],"effects":["FileSystem","Clock"]}},"stdlib":["fs"]}',
        encoding="utf-8",
    )
    probe = project / "probe.amber"
    probe.write_text(source, encoding="utf-8")
    certificate = work / "files.proof"
    cache = work / "cache"
    proved = invoke(native, "certify", project, certificate, "--cache", cache)["proved"]
    assert proved > 0 and invoke(wasi, "audit", project, certificate)["certified"] == proved
    image = work / "files.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)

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
        "large": {"file": "large-input.bin"},
        "large_output": {"output": "large-output.bin"},
    }), encoding="utf-8")
    payload = bytes.fromhex("00ff41c38280")
    (work / "input.bin").write_bytes(payload)
    destination = work / "output.bin"
    live = (
        [*native, "run-ir", image.as_posix()],
        [str(exe.resolve())],
        [wasmtime, "run", "--dir", ".", str(preview3.resolve())],
    )
    replay_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    cursor = tag("Cursor", "input", 0)
    success = None
    scan = None
    streamed = None
    busy = None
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

        destination.write_bytes(b"previous")
        over = call(host, "fs.copy_stream", "input", "output", 5, 2, files=manifest, trace=True)
        assert over["result"] == "LimitExceeded" and destination.read_bytes() == b"previous"
        assert [entry["call"] for entry in over["trace"]] == [
            "sim.file_begin", "sim.file_read_at", "sim.file_stage", "sim.file_read_at",
            "sim.file_stage", "sim.file_read_at", "sim.file_discard",
        ]
        missing = call(host, "fs.copy_stream", "missing", "output", 10, 2, files=manifest, trace=True)
        assert missing["result"] == "SourceUnavailable" and destination.read_bytes() == b"previous"
        assert [entry["call"] for entry in missing["trace"]] == [
            "sim.file_begin", "sim.file_read_at", "sim.file_discard",
        ]
        refused = call(host, "fs.copy_stream", "input", "missing", 10, 2, files=manifest, trace=True)
        assert refused["result"] == "DestinationUnavailable"
        assert refused["trace"] == [{"call": "sim.file_begin", "arguments": ["missing"], "value": False}]
        call(host, "fs.copy_stream", "input", "output", 10, 0, files=manifest, error=b"E_PRECONDITION")

        preserved = call(host, "probe.preserve_pending", "output", files=manifest, trace=True)
        assert preserved["result"] is True and destination.read_bytes() == b"pending"
        assert [entry["call"] for entry in preserved["trace"]] == [
            "sim.file_stage", "sim.file_begin", "sim.file_commit",
        ]
        assert preserved["trace"][1]["value"] is False
        assert busy is None or preserved == busy
        busy = preserved

        assert call(host, "fs.copy_stream", "empty", "output", 0, 2, files=manifest) == tag("Copied", 0)
        assert destination.read_bytes() == b""
        chunked = call(host, "fs.copy_stream", "input", "output", len(payload), 2, files=manifest, trace=True)
        assert chunked["result"] == tag("Copied", len(payload)) and destination.read_bytes() == payload
        assert chunked["trace"][0] == {"call": "sim.file_begin", "arguments": ["output"], "value": True}
        assert [entry["arguments"][1:] for entry in chunked["trace"] if entry["call"] == "sim.file_read_at"] == [
            [0, 2], [2, 2], [4, 2], [6, 1],
        ]
        assert chunked["trace"][-1]["call"] == "sim.file_commit"
        assert streamed is None or chunked == streamed
        streamed = chunked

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
    stream_trace = work / "stream.json"
    stream_trace.write_text(json.dumps(streamed), encoding="utf-8")
    busy_trace = work / "busy.json"
    busy_trace.write_text(json.dumps(busy), encoding="utf-8")
    destination.write_bytes(b"untouched by replay")
    for host in (*live, replay_host):
        assert call(host, "fs.copy_bounded", "input", "output", len(payload), replay=copy_trace, trace=True) == success
        assert call(host, "fs.copy_stream", "input", "output", len(payload), 2,
                    replay=stream_trace, trace=True) == streamed
        assert call(host, "fs.copy_stream", "input", "output", len(payload), 2,
                    replay=stream_trace) == tag("Copied", len(payload))
        assert call(host, "probe.preserve_pending", "output", replay=busy_trace, trace=True) == busy
        assert call(host, "probe.count", cursor, 20, 0, replay=scan_trace, trace=True) == scan
        assert destination.read_bytes() == b"untouched by replay"

    busy["trace"][1]["value"] = True
    busy_trace.write_text(json.dumps(busy), encoding="utf-8")
    call(replay_host, "probe.preserve_pending", "output", replay=busy_trace,
         trace=True, error=b"E_REPLAY_FILES")

    streamed["trace"].append(streamed["trace"][-1])
    stream_trace.write_text(json.dumps(streamed), encoding="utf-8")
    call(replay_host, "fs.copy_stream", "input", "output", len(payload), 2,
         replay=stream_trace, error=b"E_REPLAY_MISMATCH")
    clock = call(live[1], "probe.observe_clock", trace=True)
    clock["trace"][0]["value"] += 1
    clock_trace = work / "clock.json"
    clock_trace.write_text(json.dumps(clock), encoding="utf-8")
    for host in (*live, replay_host):
        call(host, "probe.observe_clock", replay=clock_trace, error=b"E_REPLAY_MISMATCH")

    # The source is twice the linear-memory limit of the process. Each read
    # fits, but keeping the recorded chunks would exhaust that memory.
    block = bytes(range(256)) * 4096
    large_size = 64 * len(block)
    large_input = work / "large-input.bin"
    large_output = work / "large-output.bin"
    with large_input.open("wb") as source_file:
        for _ in range(64):
            source_file.write(block)
    constrained = [wasmtime, "run", "-W", "max-memory-size=33554432", "--dir", ".", str(preview3.resolve())]
    assert call(constrained, "fs.copy_stream", "large", "large_output", large_size, len(block),
                files=manifest) == tag("Copied", large_size)
    with large_input.open("rb") as source_file, large_output.open("rb") as copied_file:
        assert file_digest(copied_file, "sha256").digest() == file_digest(source_file, "sha256").digest()

    # Record binary data whose hexadecimal JSON representation is 32 MiB.
    # A 48 MiB guest must be able to replay it without duplicating that buffer.
    replay_size = 16 * len(block)
    with large_input.open("r+b") as source_file:
        source_file.truncate(replay_size)
    large_trace = work / "large-copy.json"
    request = json.dumps({
        "function": "fs.copy_stream", "args": ["large", "large_output", replay_size, len(block)], "trace": True,
    }).encode()
    with large_trace.open("wb") as recording:
        recorded = subprocess.run([str(exe.resolve()), "--files", manifest.as_posix()],
                                  input=request, stdout=recording, stderr=subprocess.PIPE,
                                  env=environment, timeout=180)
    assert recorded.returncode == 0, recorded.stderr
    assert large_trace.stat().st_size > 32 * 1024 * 1024
    large_output.write_bytes(b"untouched by large replay")
    limited_replay = [wasmtime, "run", "-W", "max-memory-size=50331648", "--dir", ".", str(preview3.resolve())]
    assert call(limited_replay, "fs.copy_stream", "large", "large_output", replay_size, len(block),
                replay=large_trace) == tag("Copied", replay_size)
    assert large_output.read_bytes() == b"untouched by large replay"

    probe.write_text(source.replace("count(next, remaining - 1,", "count(next, remaining,"), encoding="utf-8")
    for host in (native, wasi):
        invoke(host, "certify", project, work / "invalid.proof", error=b"E_MEASURE")
        invoke(host, "audit", project, certificate, error=b"E_CERTIFICATE_BINDING")

print(f"Binary file I/O and measured streaming agree across IR, AOT and replay ({proved} audited obligations).")
