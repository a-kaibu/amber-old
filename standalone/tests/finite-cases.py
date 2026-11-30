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


flags = [f"b{i}" for i in range(9)]
parameters = ", ".join(f"{flag}: Bool" for flag in flags)
# This arm alone has 512 combinations. The preconditions exclude it.
unreachable = " + ".join(f"(if {flag} {{ {1 << i} }} else {{ 0 }})" for i, flag in enumerate(flags))
program = f"""module finite layer app;
fn choose(width: Int, {parameters}) -> Int effects {{}}
    requires width >= -2;
    requires width <= -1;
    ensures result == 4;
{{
    return if width == -2 {{ 4 }} else {{ if width == -1 {{ 4 }} else {{ {unreachable} }} }};
}}
"""

with tempfile.TemporaryDirectory(prefix="finite-cases-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "width.amber"
    source.write_text(program, encoding="utf-8")
    certificate = work / "width.proof"
    guest_certificate = work / "preview3.proof"
    for host, output in ((native, certificate), (wasi, guest_certificate)):
        assert json.loads(invoke(host, "check", source, "--json").stdout)["ok"]
        invoke(host, "certify", source, output)
    assert certificate.read_bytes() == guest_certificate.read_bytes()
    invoke(native, "audit", source, guest_certificate)
    invoke(wasi, "audit", source, certificate)

    executable = work / ("finite.exe" if windows else "finite.elf")
    wasm = work / "finite.wasm"
    invoke(native, "build", source, "--aot", "--target", target, "-o", executable)
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", wasm)
    for width in (-2, -1):
        args = [width, *([True] * len(flags))]
        request = json.dumps({"function": "choose", "args": args}).encode()
        for compiler, app in (
            (native, [str(executable.resolve())]),
            (wasi, [wasmtime, "run", str(wasm.resolve())]),
        ):
            assert json.loads(invoke(app, request=request).stdout) == 4
            result = invoke(compiler, "run", source, "choose", "--args", json.dumps(args))
            assert json.loads(result.stdout)["result"] == 4

    # The other legal input must still be tested after splitting.
    broken = program.replace("width == -1 { 4 }", "width == -1 { 5 }")
    assert broken != program
    source.write_text(broken, encoding="utf-8")
    for host in (native, wasi):
        result = invoke(host, "check", source, "--json", fails=True)
        diagnostic, = json.loads(result.stdout)["diagnostics"]
        assert "obligation failed for choose" in diagnostic["message"], diagnostic
        assert diagnostic["counterexample"]["a_width"] == -1
        invoke(host, "certify", source, work / "invalid.proof", fails=True)
        assert b"E_CERTIFICATE_BINDING" in invoke(host, "audit", source, certificate, fails=True).stderr

    # A bound inside an alternative cannot exclude every other case.
    optional_bound = program.replace("requires width <= -1;",
                                     "requires width <= 0;\n    requires width <= -1 || b0;")
    source.write_text(optional_bound, encoding="utf-8")
    for host in (native, wasi):
        invoke(host, "certify", source, work / "conditional.proof", fails=True)

print("Finite guard cases preserve every admitted input on native and Preview 3")
