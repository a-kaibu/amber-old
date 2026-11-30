import hashlib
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
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=100)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


program = """module counted layer app;

fn count(n: Int, acc: Int) -> Int effects {}
    decreases n;
    requires n >= 0;
    ensures result == n + acc;
{
    return if n == 0 { acc } else { count(n - 1, acc + 1) };
}

fn even(n: Int) -> Bool effects {}
    decreases n;
    requires n >= 0;
    ensures result == (n % 2 == 0);
{
    return if n == 0 { true } else { odd(n - 1) };
}

fn odd(n: Int) -> Bool effects {}
    decreases n;
    requires n >= 0;
    ensures result == (n % 2 == 1);
{
    return if n == 0 { false } else { even(n - 1) };
}

private fn fill_from(byte: String, n: Int, acc: String) -> String effects {}
    decreases n;
    requires text.length(byte) == 1;
    requires n >= 0;
    ensures text.length(result) == n + text.length(acc);
{
    return if n == 0 { acc } else { fill_from(byte, n - 1, acc + byte) };
}

fn fill(byte: String, n: Int) -> String effects {}
    requires text.length(byte) == 1;
    requires n >= 0;
    ensures text.length(result) == n;
{
    return fill_from(byte, n, "");
}

fn twice(n: Int) -> Int effects {}
    requires n >= 0;
    ensures result == 2 * n;
{
    return count(n, n);
}

fn optional(n: Int, present: Bool) -> Option<String> effects {}
    decreases n;
    requires n >= 0;
    ensures result == (if present { Option::<String>.Some("ok") } else { Option::<String>.None });
{
    return if n > 0 { optional(n - 1, present) }
        else { if present { Option::<String>.Some("ok") } else { Option::<String>.None } };
}
"""

with tempfile.TemporaryDirectory(prefix="measured-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "counted.amber"
    source.write_text(program, encoding="utf-8", newline="\n")
    native_proof = work / "native.proof"
    wasi_proof = work / "wasi.proof"
    for compiler, proof in ((native, native_proof), (wasi, wasi_proof)):
        invoke(compiler, "check", source)
        assert json.loads(invoke(compiler, "certify", source, proof).stdout)["proved"] > 5
    assert native_proof.read_bytes() == wasi_proof.read_bytes()
    invoke(native, "audit", source, wasi_proof)
    invoke(wasi, "audit", source, native_proof)

    executable = work / ("counted.exe" if windows else "counted.elf")
    wasm = work / "counted.wasm"
    invoke(native, "build", source, "--aot", "--target", target, "-o", executable)
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", wasm)

    calls = (("count", [160, 21], 181), ("even", [67], False), ("odd", [67], True),
             ("twice", [180], 360), ("fill", ["x", 159], "x" * 159),
             ("optional", [160, True], {"tag": "Some", "values": ["ok"]}),
             ("optional", [160, False], "None"))
    for name, args, answer in calls:
        for compiler in (native, wasi):
            output = invoke(compiler, "run", source, name, "--args", json.dumps(args)).stdout
            assert json.loads(output)["result"] == answer, (name, output)
        request = json.dumps({"function": name, "args": args}).encode()
        for app in ([str(executable.resolve())], [wasmtime, "run", str(wasm.resolve())]):
            assert json.loads(invoke(app, request=request).stdout) == answer, (name, app)

    for compiler in (native, wasi):
        output = invoke(compiler, "run", source, "count", "--args", "[10000,7]").stdout
        assert json.loads(output)["result"] == 10007

    broken = work / "broken.amber"
    missing = work / "invalid.proof"
    forged = work / "forged.proof"
    for changed, message in (
        (program.replace("count(n - 1, acc + 1)", "count(n, acc)"), b"decrease obligation"),
        (program.replace("odd(n - 1)", "odd(n)"), b"decrease obligation"),
        (program.replace("decreases n;", "decreases n - 1;", 1), b"can be negative"),
        (program.replace("decreases n;", "decreases 1 / n;", 1), b"can fail to evaluate"),
        (program.replace("{ acc } else { count", "{ acc + 1 } else { count"), b"decrease obligation"),
    ):
        broken.write_text(changed, encoding="utf-8", newline="\n")
        wrong_proof = json.loads(native_proof.read_bytes())
        wrong_proof["subject"] = hashlib.sha256(broken.read_bytes()).hexdigest()
        forged.write_text(json.dumps(wrong_proof), encoding="utf-8")
        for compiler in (native, wasi):
            rejected = invoke(compiler, "check", broken, "--json", fails=True)
            assert b"E_MEASURE" in rejected.stdout and message in rejected.stdout, rejected.stdout
            assert message in invoke(compiler, "certify", broken, missing, fails=True).stderr
            assert not missing.exists()
            assert b"E_CERTIFICATE_BINDING" in invoke(
                compiler, "audit", broken, forged, fails=True,
            ).stderr

print("Measured self and mutual calls certify, execute and reject invalid decreases on both hosts")
