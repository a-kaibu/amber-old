import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import subprocess
import sys
import tempfile


parser = argparse.ArgumentParser()
parser.add_argument("amber", type=Path)
parser.add_argument("wasmtime", type=Path, nargs="?")
parser.add_argument("component", type=Path, nargs="?")
parser.add_argument("node", type=Path, nargs="?")
parser.add_argument("--native-only", metavar="TARGET")
options = parser.parse_args()
native = [str(options.amber.resolve())]
cross_host = (options.wasmtime, options.component, options.node)
if options.native_only:
    if any(cross_host):
        parser.error("--native-only takes the compiler path and native target")
    wasi = None
else:
    if not all(cross_host):
        parser.error("expected the Wasmtime, Preview 3 compiler, and Node paths")
    wasmtime, component, node = (str(path.resolve()) for path in cross_host)
    wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
machine = os.environ.get("PROCESSOR_ARCHITEW6432", platform.machine()).lower()
target = "x86_64-linux"
if windows:
    target = "aarch64-windows" if machine in ("arm64", "aarch64") else "x86_64-windows"
if options.native_only:
    target = options.native_only
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    if error is None:
        assert result.returncode == 0, (command, result.stdout, result.stderr)
        return json.loads(result.stdout) if result.stdout else None
    assert result.returncode == 1 and error.encode() in result.stderr, (command, result.stdout, result.stderr)


def request(key, function="inputs.read_file", *other):
    return json.dumps({"function": function, "args": [key, *other], "trace": True}).encode()


def some(value):
    return {"tag": "Some", "values": [value]}


source = """module inputs layer app;
fn read_file(key: String) -> Option<String> effects { FileSystem } {
  return fs.read(key);
}
fn read_range(key: String, offset: Int, limit: Int) -> Option<String> effects { FileSystem } {
  return fs.read_at(key, offset, limit);
}
fn bounded_read(key: String, offset: Int, limit: Int) -> Bool effects { FileSystem }
  ensures result == true;
{
  return match (fs.read_at(key, offset, limit)) {
    Some(bytes) => offset >= 0 && text.length(bytes) <= limit,
    None => true,
  };
}
fn write_file(key: String, data: String) -> Bool effects { FileSystem } {
  return fs.write(key, data);
}
fn write_read(key: String, data: String) -> Option<String> effects { FileSystem } {
  return if (fs.write(key, data)) { fs.read(key) } else { Option::<String>.None };
}
fn publish_chunks(key: String, first: String, last: String) -> Bool effects { FileSystem } {
  let started = fs.stage(key, first);
  let continued = fs.stage(key, last);
  let published = fs.commit(key);
  return started && continued && published;
}
fn begin_and_publish(key: String, data: String) -> Bool effects { FileSystem } {
  let started = fs.begin(key);
  let duplicate = fs.begin(key);
  let staged = fs.stage(key, data);
  let published = fs.commit(key);
  return started && !duplicate && staged && published;
}
fn observe_staged(key: String, data: String) -> Option<String> effects { FileSystem } {
  let staged = fs.stage(key, data);
  return if (staged) { fs.read(key) } else { Option::<String>.None };
}
fn discard_staged(key: String, data: String) -> Bool effects { FileSystem } {
  let staged = fs.stage(key, data);
  let discarded = fs.discard(key);
  let published = fs.commit(key);
  return staged && discarded && !published;
}
fn interrupted(key: String, data: String) -> Bool effects { FileSystem } {
  let staged = fs.stage(key, data);
  let blocked = fs.stage("directory", data);
  return staged && blocked;
}
fn commit_only(key: String) -> Bool effects { FileSystem } {
  return fs.commit(key);
}
fn size(key: String) -> Int effects { FileSystem }
  ensures result >= -1;
{
  return match (fs.read(key)) {
    Some(data) => text.length(data),
    None => -1,
  };
}
"""

with tempfile.TemporaryDirectory(prefix="fs-effects-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = project / "policy.json"
    policy.write_text('{"layers":{"app":{"depends_on":[],"effects":["FileSystem"]}}}', encoding="utf-8")
    module = project / "read.amber"
    module.write_text(source, encoding="utf-8")
    (work / "asset.bin").write_bytes(b"\xffA\x00")
    with (work / "large.bin").open("wb") as large:
        large.seek(1 << 20)
        large.write(b"\xfftail")
    output = work / ".AMBER-WRITE-0.TMP"
    updated = work / "updated.bin"
    fixture = work / "grants.json"
    fixture.write_text(json.dumps({
        "asset": {"file": "asset.bin"},
        "large": {"file": "large.bin"},
        "missing": {"file": "absent.bin"},
        "empty": {"text": ""},
        "unicode": {"text": "雪🌄"},
        "bytes": {"bytes": "ff0080"},
        "output": {"output": output.name},
        "update": {"update": updated.name},
        "directory": {"output": "."},
        "missing_parent": {"output": "no-directory/output.bin"},
    }), encoding="utf-8")

    proof = work / "proof.json"
    obligations = invoke(native, "certify", project, proof)["proved"]
    assert obligations > 0 and invoke(wasi or native, "audit", project, proof)["certified"] == obligations
    invoke(native, "emit-go", project, work / "legacy.go", error="E_GO_EFFECT")
    invoke(native, "package", project, "legacy", work / "legacy.go", error="E_GO_EFFECT")

    exe = work / ("reader.exe" if windows else "reader")
    invoke(native, "build", project, "--aot", "--target", target, "-o", exe)
    hosts = [
        [*native, "run", project.as_posix()],
        [str(exe.resolve())],
    ]
    browser_command = None
    if wasi:
        p3 = work / "reader.component.wasm"
        browser = work / "reader.wasm"
        invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", p3)
        invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
        hosts += [[*wasi, "run", project.as_posix()], [wasmtime, "run", "--dir", ".", str(p3.resolve())]]
        browser_command = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    replay_host = browser_command or hosts[-1]
    expected = {
        "asset": some({"bytes": "ff4100"}),
        "missing": "None",
        "empty": some(""),
        "unicode": some("雪🌄"),
        "bytes": some({"bytes": "ff0080"}),
        "asset.bin": "None",
    }
    first = {
        "result": expected["asset"],
        "seed": 1,
        "trace": [{"call": "sim.file_read", "arguments": ["asset"], "value": expected["asset"]}],
    }
    for host in hosts:
        assert invoke(host, "--files", fixture, request=request("asset")) == first
        for key, value in expected.items():
            assert invoke(host, "--files", fixture, request=request(key))["result"] == value
        assert invoke(host, "--files", fixture, request=request("asset", "inputs.size"))["result"] == 3
        assert invoke(host, "--files", fixture, request=request({"bytes": "ff"}))["result"] == "None"
        assert invoke(host, request=request("asset"))["result"] == "None"
    if browser_command:
        assert invoke(browser_command, request=request("asset"))["result"] == "None"
        assert invoke(browser_command, request=request("output", "inputs.write_file", "text"))["result"] is False

    ranges = (
        ("asset", 0, 1, some({"bytes": "ff"})),
        ("asset", 1, 1, some("A")),
        ("asset", 2, 128, some("\0")),
        ("asset", 3, 1, some("")),
        ("asset", 0, 0, some("")),
        ("asset", 2**60, 1, some("")),
        ("asset", 2**129, 1, some("")),
        ("asset", 1, 2**129, some("A\0")),
        ("asset", -1, 1, "None"),
        ("asset", 1, -1, "None"),
        ("large", 1 << 20, 2, some({"bytes": "ff74"})),
        ("unicode", 1, 2, some({"bytes": "9baa"})),
        ("bytes", 1, 1, some("\0")),
        ("empty", 0, 5, some("")),
        ("missing", 0, 0, "None"),
        ("output", 0, 0, "None"),
    )
    range_request = request("asset", "inputs.read_range", 0, 1)
    ranged = {
        "result": some({"bytes": "ff"}),
        "seed": 1,
        "trace": [{"call": "sim.file_read_at", "arguments": ["asset", 0, 1], "value": some({"bytes": "ff"})}],
    }
    for host in hosts:
        for name, offset, limit, value in ranges:
            assert invoke(host, "--files", fixture,
                          request=request(name, "inputs.read_range", offset, limit))["result"] == value
        assert invoke(host, "--files", fixture, request=range_request) == ranged
        assert invoke(host, "--files", fixture,
                      request=request("asset", "inputs.bounded_read", 0, 1))["result"] is True

    range_trace = work / "range-trace.json"
    range_trace.write_text(json.dumps(ranged), encoding="utf-8")

    update_request = request("update", "inputs.write_read", {"bytes": "0001ff"})
    write_event = {"call": "sim.file_write", "arguments": ["update", {"bytes": "0001ff"}], "value": True}
    read_event = {"call": "sim.file_read", "arguments": ["update"], "value": some({"bytes": "0001ff"})}
    written = {"result": some({"bytes": "0001ff"}), "seed": 1, "trace": [write_event, read_event]}
    write_trace = work / "write-trace.json"
    write_trace.write_text(json.dumps(written), encoding="utf-8")
    for host in hosts:
        output.unlink(missing_ok=True)
        updated.unlink(missing_ok=True)
        assert invoke(host, "--files", fixture, request=request("update"))["result"] == "None"
        assert invoke(host, "--files", fixture, request=update_request) == written
        assert updated.read_bytes() == b"\x00\x01\xff"
        assert invoke(host, "--files", fixture, request=request("output", "inputs.write_file", "雪"))["result"] is True
        assert output.read_bytes() == "雪".encode()
        assert invoke(host, "--files", fixture, request=request("output"))["result"] == "None"
        assert invoke(host, "--files", fixture, request=request("update", "inputs.write_file", ""))["result"] is True
        assert updated.read_bytes() == b""
        for name in ("asset", "empty", "bytes", "not_granted", output.name, {"bytes": "ff"}):
            assert invoke(host, "--files", fixture, request=request(name, "inputs.write_file", "x"))["result"] is False
        assert (work / "asset.bin").read_bytes() == b"\xffA\x00"
        invoke(host, "--files", fixture, request=request("directory", "inputs.write_file", "x"), error="E_FILES")
        invoke(host, "--files", fixture, request=request("missing_parent", "inputs.write_file", "x"), error="E_FILES")
        assert [path for path in work.iterdir()
                if path.name.lower().startswith(".amber-write-") and path != output] == []
        assert invoke(host, "--replay", write_trace, request=update_request) == written
        assert updated.read_bytes() == b""
        invoke(host, "--replay", write_trace, request=request("update", "inputs.write_read", "x"), error="E_REPLAY_FILES")
    if browser_command:
        assert invoke(browser_command, "--replay", write_trace, request=update_request) == written
    write_event["value"] = "true"
    write_trace.write_text(json.dumps(written), encoding="utf-8")
    invoke(replay_host, "--replay", write_trace, request=update_request, error="E_REPLAY_FILES")

    def chunk_event(chunk):
        return {
            "call": "sim.file_stage",
            "arguments": ["update", {"length": len(chunk), "sha256": hashlib.sha256(chunk).hexdigest()}],
            "value": True,
        }

    chunk_request = request("update", "inputs.publish_chunks", {"bytes": "ff00"}, "雪")
    chunk_record = {
        "result": True,
        "seed": 1,
        "trace": [
            chunk_event(b"\xff\x00"),
            chunk_event("雪".encode()),
            {"call": "sim.file_commit", "arguments": ["update"], "value": True},
        ],
    }
    chunk_trace = work / "chunks.json"
    chunk_trace.write_text(json.dumps(chunk_record), encoding="utf-8")
    begin_request = request("update", "inputs.begin_and_publish", "reserved")
    begun = {"result": True, "seed": 1, "trace": [
        {"call": "sim.file_begin", "arguments": ["update"], "value": True},
        {"call": "sim.file_begin", "arguments": ["update"], "value": False},
        chunk_event(b"reserved"),
        {"call": "sim.file_commit", "arguments": ["update"], "value": True},
    ]}
    begin_trace = work / "begin.json"
    begin_trace.write_text(json.dumps(begun), encoding="utf-8")
    for host in hosts:
        assert invoke(host, "--files", fixture, request=begin_request) == begun
        assert updated.read_bytes() == b"reserved"
        updated.write_bytes(b"existing file")
        assert invoke(host, "--files", fixture, request=chunk_request) == chunk_record
        assert updated.read_bytes() == b"\xff\x00" + "雪".encode()
        assert invoke(host, "--files", fixture,
                      request=request("update", "inputs.publish_chunks", "", ""))["result"] is True
        assert updated.read_bytes() == b""
        updated.write_bytes(b"stable")
        assert invoke(host, "--files", fixture, request=request("update", "inputs.observe_staged", "pending"))["result"] == some("stable")
        assert invoke(host, "--files", fixture, request=request("update", "inputs.discard_staged", "pending"))["result"] is True
        assert invoke(host, "--files", fixture, request=request("update", "inputs.commit_only"))["result"] is False
        invoke(host, "--files", fixture, request=request("update", "inputs.interrupted", "pending"), error="E_FILES")
        assert updated.read_bytes() == b"stable"
        assert not any(path.name.lower().startswith(".amber-write-") and path != output for path in work.iterdir())
        assert invoke(host, "--files", fixture,
                      request=request("asset", "inputs.publish_chunks", "forbidden", "data"))["result"] is False
        assert invoke(host, "--replay", chunk_trace, request=chunk_request) == chunk_record
        assert updated.read_bytes() == b"stable"
    if browser_command:
        assert invoke(browser_command, "--replay", chunk_trace, request=chunk_request) == chunk_record
    assert invoke(replay_host, "--replay", begin_trace, request=begin_request) == begun
    invoke(replay_host, "--replay", chunk_trace,
           request=request("update", "inputs.publish_chunks", {"bytes": "ff01"}, "雪"), error="E_REPLAY_FILES")
    chunk_record["trace"] = chunk_record["trace"][-1:]
    chunk_trace.write_text(json.dumps(chunk_record), encoding="utf-8")
    invoke(replay_host, "--replay", chunk_trace, request=request("update", "inputs.commit_only"),
           error="E_REPLAY_FILES")

    trace = work / "trace.json"
    trace.write_text(json.dumps(first), encoding="utf-8")
    (work / "asset.bin").write_bytes(b"changed on disk")
    for host in hosts:
        assert invoke(host, "--replay", trace, request=request("asset")) == first
        invoke(host, "--replay", trace, request=request("unicode"), error="E_REPLAY_FILES")
        invoke(host, "--files", fixture, "--replay", trace, request=request("asset"), error="E_FILES")
    if browser_command:
        assert invoke(browser_command, "--replay", trace, request=request("asset")) == first
    for host in hosts + ([browser_command] if browser_command else []):
        assert invoke(host, "--replay", range_trace, request=range_request) == ranged
        invoke(host, "--replay", range_trace, request=request("asset", "inputs.read_range", 0, 2),
               error="E_REPLAY_FILES")
    ranged["trace"][0]["value"] = some("oversized")
    range_trace.write_text(json.dumps(ranged), encoding="utf-8")
    invoke(replay_host, "--replay", range_trace, request=range_request, error="E_REPLAY_FILES")
    ranged["trace"][0].update(arguments=["asset", -1, 1], value=some(""))
    range_trace.write_text(json.dumps(ranged), encoding="utf-8")
    invoke(replay_host, "--replay", range_trace,
           request=request("asset", "inputs.read_range", -1, 1), error="E_REPLAY_FILES")
    first["trace"][0]["value"] = some({"bytes": "xyz1"})
    trace.write_text(json.dumps(first), encoding="utf-8")
    invoke(replay_host, "--replay", trace, request=request("asset"), error="E_REPLAY_FILES")

    bad_manifest = work / "bad-grants.json"
    bad_manifest.write_text('{"asset":{"text":"first"},"asset":{"text":"second"}}', encoding="utf-8")
    invoke(native, "run", project, "--files", bad_manifest, request=request("asset"), error="E_FILES")
    bad_manifest.write_text('{"asset":{"file":"."}}', encoding="utf-8")
    invoke(native, "run", project, "--files", bad_manifest, request=request("asset"), error="E_FILES")
    approved_policy = policy.read_text(encoding="utf-8")
    policy.write_text('{"layers":{"app":{"depends_on":[],"effects":[]}}}', encoding="utf-8")
    invoke(native, "check", project, error="layer app does not allow FileSystem")
    policy.write_text(approved_policy, encoding="utf-8")
    module.write_text(source.replace("effects { FileSystem }", "effects {}"), encoding="utf-8")
    invoke(native, "check", project, error="operation requires the FileSystem effect")
    module.write_text("""module inputs layer app;
fn implicit_write(key: String) -> Bool effects {} {
  return fs.write(key, "x");
}
""", encoding="utf-8")
    invoke(native, "check", project, error="operation requires the FileSystem effect")

tested = target if options.native_only else f"{target}, Preview 3 and browser"
print(f"File ranges, staged writes, certificate audit and replay agree on {tested} AOT")
