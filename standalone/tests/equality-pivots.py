import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


program = """module pivots layer app;
fn guard(x0: Int, x1: Int, x2: Int, x3: Int, x4: Int, x5: Int) -> Bool effects {}
    ensures result;
{
    return !((2*x0 + 2*x1 + 3*x2 - x3 - 3*x4 == -4)
        && (2*x0 + 2*x1 + 2*x2 + x3 - 2*x5 == -1)
        && (x2 + 3*x3 - x4 + 2*x5 == -4)
        && (2*x0 - x2 + x3 + 2*x5 == 0)
        && (2*x1 - 3*x3 + 3*x4 - x5 <= 3)
        && (-3*x0 + 2*x1 + x2 - 3*x3 + 2*x5 <= 1)
        && (3*x0 - 2*x1 - 3*x4 <= -4)
        && (x0 - 2*x4 <= -2));
}
"""

with tempfile.TemporaryDirectory(prefix="equality-pivots-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "pivots.amber"
    source.write_text(program, encoding="utf-8")
    certificate = work / "native.proof"
    guest_certificate = work / "preview3.proof"
    for host, output in ((native, certificate), (wasi, guest_certificate)):
        assert json.loads(invoke(host, "check", source, "--json").stdout)["ok"]
        invoke(host, "certify", source, output)
    assert certificate.read_bytes() == guest_certificate.read_bytes()
    invoke(native, "audit", source, guest_certificate)
    invoke(wasi, "audit", source, certificate)
    obligations = json.loads(certificate.read_bytes())["obligations"]
    assert any(item["evidence"]["answer"] == "integer_unsat" for item in obligations)

    executable = work / ("pivots.exe" if windows else "pivots.elf")
    wasm = work / "pivots.wasm"
    invoke(native, "build", source, "--aot", "--target", target, "-o", executable)
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", wasm)
    args = [-7, 19, -25, 7, -18, -9]
    request = json.dumps({"function": "guard", "args": args}).encode()
    for compiler, app in (
        (native, [str(executable.resolve())]),
        (wasi, [wasmtime, "run", str(wasm.resolve())]),
    ):
        assert json.loads(invoke(app, request=request).stdout) is True
        result = invoke(compiler, "run", source, "guard", "--args", json.dumps(args))
        assert json.loads(result.stdout)["result"] is True

    # Relax the last inequality and fix one free variable to exhibit a model.
    broken = program.replace("(x0 - 2*x4 <= -2)", "(x0 - 2*x4 <= 29) && (x4 == -18)")
    assert broken != program
    source.write_text(broken, encoding="utf-8")
    for host in (native, wasi):
        result = invoke(host, "check", source, "--json", fails=True)
        diagnostic, = json.loads(result.stdout)["diagnostics"]
        assert diagnostic["counterexample"] == {f"a_x{i}": value for i, value in enumerate(args)}
        assert b"E_CERTIFICATE_BINDING" in invoke(host, "audit", source, certificate, fails=True).stderr

print("Unit equality substitution certifies dense integer constraints on native and Preview 3")
