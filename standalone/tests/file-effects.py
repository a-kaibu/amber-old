import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(value).resolve()) for value in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    if error is None:
        assert result.returncode == 0, (command, result.stdout, result.stderr)
        return json.loads(result.stdout) if result.stdout else None
    assert result.returncode == 1 and error.encode() in result.stderr, (command, result.stdout, result.stderr)


def request(key, function="inputs.read_file"):
    return json.dumps({"function": function, "args": [key], "trace": True}).encode()


def some(value):
    return {"tag": "Some", "values": [value]}


source = """module inputs layer app;
fn read_file(key: String) -> Option<String> effects { FileSystem } {
  return fs.read(key);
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
    fixture = work / "grants.json"
    fixture.write_text(json.dumps({
        "asset": {"file": "asset.bin"},
        "missing": {"file": "absent.bin"},
        "empty": {"text": ""},
        "unicode": {"text": "雪🌄"},
        "bytes": {"bytes": "ff0080"},
    }), encoding="utf-8")

    proof = work / "proof.json"
    obligations = invoke(native, "certify", project, proof)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    invoke(native, "emit-go", project, work / "legacy.go", error="E_GO_EFFECT")
    invoke(native, "package", project, "legacy", work / "legacy.go", error="E_GO_EFFECT")

    exe = work / ("reader.exe" if windows else "reader")
    p3 = work / "reader.component.wasm"
    browser = work / "reader.wasm"
    invoke(native, "build", project, *(["--aot"] if windows else []), "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [*native, "run", project.as_posix()],
        [*wasi, "run", project.as_posix()],
        [str(exe.resolve())],
        [wasmtime, "run", "--dir", ".", str(p3.resolve())],
    )
    browser_command = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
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
    assert invoke(browser_command, request=request("asset"))["result"] == "None"

    trace = work / "trace.json"
    trace.write_text(json.dumps(first), encoding="utf-8")
    (work / "asset.bin").write_bytes(b"changed on disk")
    for host in hosts:
        assert invoke(host, "--replay", trace, request=request("asset")) == first
        invoke(host, "--replay", trace, request=request("unicode"), error="E_REPLAY_FILES")
        invoke(host, "--files", fixture, "--replay", trace, request=request("asset"), error="E_FILES")
    assert invoke(browser_command, "--replay", trace, request=request("asset")) == first
    first["trace"][0]["value"] = some({"bytes": "xyz1"})
    trace.write_text(json.dumps(first), encoding="utf-8")
    invoke(browser_command, "--replay", trace, request=request("asset"), error="E_REPLAY_FILES")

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

print("File grants, certificate audit and replay agree on native, Preview 3 and browser AOT")
