import hashlib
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
suffix = ".exe" if windows else ".elf"
environment = {**os.environ, "PATH": ""}
source = Path("standalone/tests/dynamic-division.amber")


def invoke(host, *args, data=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(
        command, input=data, env=environment, capture_output=True, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


def calculate(value, divisor):
    remainder = value % abs(divisor)
    return (value - remainder) // divisor, remainder


def send(host, function, arguments, fails=False):
    data = json.dumps({"function": function, "args": arguments}).encode()
    return invoke(host, data=data, fails=fails)


with tempfile.TemporaryDirectory(prefix="dynamic-division-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())

    proof = work / "proof.json"
    cache = work / "cache"
    first = json.loads(invoke(native, "certify", source, proof, "--cache", cache).stdout)
    assert first["proved"] > 0
    repeated = work / "repeated.json"
    second = json.loads(invoke(wasi, "certify", source, repeated, "--cache", cache).stdout)
    assert second["reused"] == first["proved"] and second["proved"] == 0
    assert repeated.read_bytes() == proof.read_bytes()
    invoke(wasi, "audit", source, proof)

    binary = work / f"commands{suffix}"
    component = work / "commands.wasm"
    cross = work / f"from-preview3{suffix}"
    invoke(native, "build", source, "--aot", "--target", target, "-o", binary)
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", component)
    invoke(wasi, "build", source, "--aot", "--target", target, "-o", cross)
    assert binary.read_bytes() == cross.read_bytes()
    commands = ([str(binary.resolve())], [wasmtime, "run", str(component.resolve())])

    for value, divisor in [(17, 5), (-17, 5), (17, -5), (-17, -5), (0, -5), (2**140, -(2**64 + 1)), (-2**140, 2**64 + 1)]:
        wanted = calculate(value, divisor)
        for function, expected in zip(("quotient", "remainder"), wanted):
            for host in (native, wasi):
                outcome = invoke(host, "run", source, function, "--args", json.dumps([value, divisor]))
                assert json.loads(outcome.stdout)["result"] == expected
            for host in commands:
                assert json.loads(send(host, function, [value, divisor]).stdout) == expected

    some = lambda value: {"tag": "Some", "values": [value]}
    for host in commands:
        assert json.loads(send(host, "guarded", [0, "None"]).stdout) == -1
        assert json.loads(send(host, "guarded", [2, some(3)]).stdout) == 3
        assert json.loads(send(host, "guarded_zero", [11, 0]).stdout) == 11
        assert json.loads(send(host, "step", [-17, -4]).stdout) == calculate(-16, -3)[0]
        for divisor in (2, 3, 4):
            assert json.loads(send(host, "bounded", [-17, divisor]).stdout) == calculate(-17, divisor)[0]
        for function, arguments in [("quotient", [9, 0]), ("bounded", [9, 5]), ("guarded", [0, some(0)]), ("guarded", [3, some(2)])]:
            assert b"E_PRECONDITION" in send(host, function, arguments, fails=True).stderr

    invalid = work / "invalid.amber"
    invalid.write_text("""module unsafe_quotient layer app;
fn divide(value: Int, divisor: Int) -> Int effects {}
{
    return value / divisor;
}
""")
    forged = json.loads(proof.read_bytes())
    forged["subject"] = hashlib.sha256(invalid.read_bytes()).hexdigest()
    repeated.write_text(json.dumps(forged))
    for host in (native, wasi):
        failed = invoke(host, "check", invalid, "--json", fails=True)
        assert b"obligation failed" in failed.stdout, failed.stdout
        invoke(host, "certify", invalid, work / "invalid.json", fails=True)
        invoke(host, "audit", invalid, repeated, fails=True)
        invoke(host, "build", invalid, "--aot", "-o", work / "invalid", fails=True)

    invalid.write_text("""module incorrect_quotient layer app;
fn divide(value: Int, divisor: Int) -> Int effects {}
    requires divisor != 0;
    ensures result == 0;
{
    return value / divisor;
}
""")
    for host in (native, wasi):
        failed = invoke(host, "check", invalid, "--json", fails=True)
        witness = json.loads(failed.stdout)["diagnostics"][0]["counterexample"]
        assert calculate(witness["a_value"], witness["a_divisor"])[0] != 0, witness

    go = work / "commands.go"
    invoke(native, "emit-go", source, go)
    invoke(wasi, "validate-go", source, go, "--strict")
    contents = go.read_text(encoding="utf8")
    division = "return amber.Div(a_value, a_divisor)"
    assert division in contents
    go.write_text(contents.replace(division, "return amber.Mod(a_value, a_divisor)", 1), encoding="utf8")
    rejected = invoke(native, "validate-go", source, go, "--strict", fails=True)
    assert b"E_GO_EQUIVALENCE" in rejected.stderr, rejected.stderr

print("Dynamic division proofs, checked counterexamples and AOT agree")
