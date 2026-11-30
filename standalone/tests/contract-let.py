import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
source = Path("standalone/tests/contract-let.amber")
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None, fails=False):
    result = subprocess.run(
        [*host, *map(str, args)], capture_output=True, input=request, env=environment, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


positive = [
    ("add_pair", [3, 5], 8),
    ("even_value", [-6], -6),
    ("indexed", [2, 2], 2),
    ("checked_divide", [11, 0], 11),
    ("checked_divide", [11, 5], 2),
    ("checked_label", ["雪😀", "xyz"], "雪😀"),
    ("checked_label", [{"bytes": "80ff00"}, "x"], {"bytes": "80ff00"}),
    ("count_or_zero", ["None"], 0),
    ("count_or_zero", [{"tag": "Some", "values": [42]}], 42),
    ("unchanged", [9], 0),
]
rejected_calls = [
    ("add_pair", [1, 2]),
    ("even_value", [3]),
    ("indexed", [2, 3]),
    ("checked_divide", [-3, 2]),
    ("checked_label", ["x", "long"]),
]
unproved = [
    "fn entry() -> Bool effects {} requires let unused = 1 / 0 in true; { return true; }",
    "fn entry() -> Bool effects {} ensures let unused = 1 / 0 in true; { return true; }",
    "fn entry() -> Bool effects {} ensures let divisor = 0 in 1 / divisor == 0; { return true; }",
    "type Broken = Int where let unused = 1 / (self - self) in true;\n"
    "fn entry(value: Broken) -> Int effects {} { return value; }",
]
malformed = [
    ("fn entry(value: Int) -> Bool effects {} requires let value = 1 in true; { return true; }",
     "duplicate specification local"),
    ("fn entry() -> Bool effects {} requires let hidden = 1 in true; ensures hidden == 1; { return true; }",
     "unknown value hidden"),
    ("fn entry() -> Bool effects {} ensures result; { return let local = 1 in local == 1; }",
     "let expressions are only allowed in specifications"),
]


with tempfile.TemporaryDirectory(prefix="contract-let-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    proof = work / "proof.json"
    invoke(native, "certify", source, proof)
    invoke(wasi, "audit", source, proof)
    native_output = work / "sample"
    wasm_output = work / "sample.wasm"
    invoke(native, "build", source, "--aot", "-o", native_output)
    invoke(wasi, "build", source, "--aot", "-o", wasm_output)
    apps = ([str(native_output)], [wasmtime, "run", str(wasm_output)])

    for function, args, expected in positive:
        request = json.dumps({"function": function, "args": args}).encode()
        for app in apps:
            assert json.loads(invoke(app, request=request).stdout) == expected, (function, args)
        for host in (native, wasi):
            report = invoke(host, "run", source, function, "--args", json.dumps(args))
            assert json.loads(report.stdout)["result"] == expected, (function, args)

    for function, args in rejected_calls:
        request = json.dumps({"function": function, "args": args}).encode()
        for app in apps:
            assert b"E_PRECONDITION" in invoke(app, request=request, fails=True).stderr

    bad_source = work / "bad.amber"
    for declaration in unproved:
        bad_source.write_text(f"module invalid layer domain;\n{declaration}\n", encoding="utf-8")
        checked = invoke(native, "check", bad_source, "--json", fails=True)
        assert b"E_CONTRACT_SAFETY" in checked.stdout, checked.stdout
        invoke(native, "certify", bad_source, work / "bad-proof.json", fails=True)
        invoke(wasi, "audit", bad_source, proof, fails=True)

    for declaration, problem in malformed:
        bad_source.write_text(f"module invalid layer domain;\n{declaration}\n", encoding="utf-8")
        checked = invoke(native, "check", bad_source, "--json", fails=True)
        assert problem.encode() in checked.stdout, checked.stdout

    pure = work / "pure.amber"
    implemented = source.read_text(encoding="utf-8").split("fn unchanged", 1)[0]
    pure.write_text(implemented, encoding="utf-8")
    candidate = work / "pure.go"
    invoke(native, "emit-go", pure, candidate)
    verified = invoke(wasi, "validate-go", pure, candidate, "--strict")
    assert set(json.loads(verified.stdout)["verified"]) == {
        f"a_{name}" for name, _, _ in positive if name != "unchanged"
    }

print("Specification locals preserve evaluation safety, scope and native / Preview 3 execution")
