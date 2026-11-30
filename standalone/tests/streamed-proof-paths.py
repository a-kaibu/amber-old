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
pairs = [flag for i in range(9) for flag in (f"b{i}", f"c{i}")]
boolean_args = ", ".join(f"{flag}: Bool" for flag in pairs)
clauses = " && ".join(f"(b{i} || c{i})" for i in range(9))
numeric_args = ", ".join(f"{flag}: Bool" for flag in flags)
precondition = " && ".join(f"!{flag}" for flag in flags)
total = " + ".join(f"(if {flag} {{ {1 << i} }} else {{ 0 }})" for i, flag in enumerate(flags))

program = f"""module streamed layer app;
fn guard({boolean_args}) -> Bool effects {{}}
    ensures result;
{{
    return !({clauses} && !b0 && !c0);
}}

fn total({numeric_args}) -> Int effects {{}}
    requires {precondition};
    ensures result == 0;
{{
    return {total};
}}
"""

with tempfile.TemporaryDirectory(prefix="streamed-proof-paths-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "guard.amber"
    source.write_text(program, encoding="utf-8")
    certificate = work / "native.proof"
    guest = work / "preview3.proof"
    invoke(native, "certify", source, certificate)
    invoke(wasi, "certify", source, guest)
    assert certificate.read_bytes() == guest.read_bytes()
    invoke(native, "audit", source, guest)
    invoke(wasi, "audit", source, certificate)

    executable = work / ("streamed.exe" if windows else "streamed.elf")
    wasm = work / "streamed.wasm"
    invoke(native, "build", source, "--aot", "--target", target, "-o", executable)
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", wasm)
    for function, args, expected in (
        ("guard", [True, False] * len(flags), True),
        ("total", [False] * len(flags), 0),
    ):
        request = json.dumps({"function": function, "args": args}).encode()
        for compiler, app in (
            (native, [str(executable.resolve())]),
            (wasi, [wasmtime, "run", str(wasm.resolve())]),
        ):
            assert json.loads(invoke(app, request=request).stdout) == expected
            result = invoke(compiler, "run", source, function, "--args", json.dumps(args))
            assert json.loads(result.stdout)["result"] == expected

    source.write_text(program.replace(" && !c0", "", 1), encoding="utf-8")
    for host in (native, wasi):
        result = invoke(host, "check", source, "--json", fails=True)
        diagnostic, = json.loads(result.stdout)["diagnostics"]
        model = diagnostic["counterexample"]
        assert not model["a_b0"] and model["a_c0"]
        assert all(model[f"a_b{i}"] or model[f"a_c{i}"] for i in range(len(flags)))
        assert b"E_CERTIFICATE_BINDING" in invoke(host, "audit", source, certificate, fails=True).stderr

    source.write_text(program.replace("requires !b0 && ", "requires "), encoding="utf-8")
    for host in (native, wasi):
        result = invoke(host, "check", source, "--json", fails=True)
        diagnostic, = json.loads(result.stdout)["diagnostics"]
        model = diagnostic["counterexample"]
        assert model["a_b0"] and not any(model[f"a_b{i}"] for i in range(1, len(flags)))

print("Streaming prunes Boolean and integer paths and preserves checked witnesses")
