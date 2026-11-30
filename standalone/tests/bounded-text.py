import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


def model_bytes(value):
    return value.encode() if isinstance(value, str) else bytes.fromhex(value["bytes"])


with tempfile.TemporaryDirectory(prefix="bounded-text-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["bytes"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    source = project / "codec.amber"
    program = """module codec layer app;
fn byte_roundtrip(value: String) -> Option<String> effects {}
    requires text.length(value) == 1;
    ensures result == Option::<String>.Some(value);
{
    return Option::<String>.Some(bytes.from_byte(text.byte(value, 0)));
}

fn rejoin(value: String) -> Option<String> effects {}
    requires text.length(value) == 3;
    ensures result == Option::<String>.Some(value);
{
    return Option::<String>.Some(
        text.slice(value, 0, 1) + text.slice(value, 1, 2) + text.slice(value, 2, 3));
}
"""
    source.write_text(program, encoding="utf-8")
    certificate = work / "native.proof"
    guest_certificate = work / "preview3.proof"
    for host, output in ((native, certificate), (wasi, guest_certificate)):
        assert json.loads(invoke(host, "check", project, "--json").stdout)["ok"]
        invoke(host, "certify", project, output)
    assert certificate.read_bytes() == guest_certificate.read_bytes()
    invoke(native, "audit", project, guest_certificate)
    invoke(wasi, "audit", project, certificate)

    executable = work / ("codec.exe" if windows else "codec.elf")
    component = work / "codec.wasm"
    invoke(native, "build", project, "--aot", "--target", target, "-o", executable)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", component)
    applications = ([str(executable.resolve())], [wasmtime, "run", str(component.resolve())])
    for function, value in (
        ("codec.byte_roundtrip", "\0"),
        ("codec.byte_roundtrip", {"bytes": "ff"}),
        ("codec.rejoin", "\u96ea"),
        ("codec.rejoin", {"bytes": "0001ff"}),
    ):
        expected = {"tag": "Some", "values": [value]}
        request = json.dumps({"function": function, "args": [value]}).encode()
        for compiler, app in zip((native, wasi), applications):
            answer = json.loads(invoke(app, request=request).stdout)
            assert answer == expected, (function, value, answer)
            args = json.dumps([value])
            interpreted = json.loads(invoke(compiler, "run", project, function, "--args", args).stdout)
            assert interpreted["result"] == expected, (function, value, interpreted)

    # Keep the length the same while changing a byte of the payload.
    broken = program.replace("bytes.from_byte(text.byte(value, 0))",
                             "bytes.from_byte((text.byte(value, 0) + 1) % 256)")
    assert broken != program
    source.write_text(broken, encoding="utf-8")
    for host in (native, wasi):
        result = invoke(host, "check", project, "--json", fails=True)
        diagnostic, = json.loads(result.stdout)["diagnostics"]
        assert "obligation failed for codec.byte_roundtrip" in diagnostic["message"], diagnostic
        assert len(model_bytes(diagnostic["counterexample"]["a_value"])) == 1
        invoke(host, "certify", project, work / "invalid.proof", fails=True)
        assert b"E_CERTIFICATE_BINDING" in invoke(host, "audit", project, certificate,
                                                  fails=True).stderr

    # Evaluation still needs a checked slice bound, even when the property is
    # just equality with the original value.
    source.write_text(program.replace("text.length(value) == 3", "text.length(value) <= 3"),
                      encoding="utf-8")
    for host in (native, wasi):
        result = invoke(host, "check", project, "--json", fails=True)
        diagnostic, = json.loads(result.stdout)["diagnostics"]
        assert len(model_bytes(diagnostic["counterexample"]["a_value"])) < 3, diagnostic

print("Bounded String equality uses contents inside Option on native and Preview 3")
