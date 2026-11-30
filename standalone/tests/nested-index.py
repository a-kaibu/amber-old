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
environment = {**os.environ, "PATH": ""}
source = Path("standalone/tests/nested-index.amber")


def execute(command, *args, data=None, fails=False):
    result = subprocess.run(
        [*command, *map(str, args)], input=data, env=environment,
        capture_output=True, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


def tagged(tag, *values):
    return {"tag": tag, "values": list(values)}


def arguments(values):
    return json.dumps(values, separators=(",", ":"))


def request(function, values):
    return json.dumps({"function": function, "args": values}).encode()


with tempfile.TemporaryDirectory(prefix="nested-index-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())

    proof = work / "valid.json"
    certificate = work / "wasi.json"
    execute(native, "certify", source, proof)
    execute(wasi, "certify", source, certificate)
    assert certificate.read_bytes() == proof.read_bytes()
    execute(wasi, "audit", source, proof)

    binary = work / "nested"
    component = work / "nested.wasm"
    execute(native, "build", source, "--aot", "-o", binary)
    execute(wasi, "build", source, "--aot", "-o", component)
    cross = work / "cross"
    execute(wasi, "build", source, "--aot", "--target", "x86_64-linux", "-o", cross)
    assert binary.read_bytes() == cross.read_bytes()

    packet = tagged("Slot", tagged("Both", 1, tagged("Items", 1, 3)))
    cases = [
        ("maybe", [4, 3], tagged("Some", 3)),
        ("maybe", [0, 0], "None"),
        ("forward", [4, tagged("Some", 3)], tagged("Some", 3)),
        ("unwrap", [-1, "None"], -1),
        ("run", [4, 3], 3),
        ("run", [4, 4], -1),
        ("pack", [1], packet),
        ("lookup", [packet], 3),
        ("take_option", [tagged("Some", 3)], tagged("Some", 3)),
        ("mixed", [False, 1], tagged("Some", 3)),
        ("bounded", [4, tagged("Ok", 4)], 4),
        ("bounded", [0, tagged("Err", True)], -1),
        ("guarded_payload", [1, tagged("Some", 0)], 0),
        ("guarded_payload", [0, "None"], -1),
        ("expose", [3], tagged("Some", 3)),
    ]
    failures = [
        ("unwrap", [3, tagged("Some", 3)]),
        ("unwrap", [4, tagged("Some", -1)]),
        ("unwrap", [0, tagged("Some", 0)]),
        ("bounded", [5, tagged("Ok", 5)]),
        ("guarded_payload", [0, tagged("Some", 0)]),
        ("guarded_payload", [2, tagged("Some", 0)]),
        ("lookup", [tagged("Slot", tagged("Both", 0, tagged("Items", 4, 3)))]),
        ("lookup", [tagged("Slot", tagged("Both", 2, tagged("Items", 0, 3)))]),
    ]
    for function, values, expected in cases:
        for host in (native, wasi):
            outcome = execute(host, "run", source, function, "--args", arguments(values))
            assert json.loads(outcome.stdout)["result"] == expected, outcome.stdout
        for host in ([str(binary)], [wasmtime, "run", str(component)]):
            assert json.loads(execute(host, data=request(function, values)).stdout) == expected
    for function, values in failures:
        for host in (native, wasi):
            failure = execute(host, "run", source, function, "--args", arguments(values), fails=True)
            assert b"E_PRECONDITION" in failure.stderr, failure.stderr
        for host in ([str(binary)], [wasmtime, "run", str(component)]):
            failure = execute(host, data=request(function, values), fails=True)
            assert b"E_PRECONDITION" in failure.stderr, failure.stderr

    invalid = work / "invalid.amber"
    invalid.write_text("""module nested_invalid layer app;
fn forged() -> Option<Index<4>> effects {} {
    return Option::<Int>.Some(4);
}
""")
    checked_proof = json.loads(proof.read_bytes())
    checked_proof["subject"] = hashlib.sha256(invalid.read_bytes()).hexdigest()
    certificate.write_text(json.dumps(checked_proof))
    for host in (native, wasi):
        failure = execute(host, "check", invalid, "--json", fails=True)
        assert b"obligation failed" in failure.stdout, failure.stdout
        execute(host, "certify", invalid, work / "invalid-proof.json", fails=True)
        execute(host, "audit", invalid, certificate, fails=True)
        execute(host, "build", invalid, "--aot", "-o", work / "invalid-output", fails=True)

    out_of_scope = work / "out-of-scope.amber"
    out_of_scope.write_text("""module nested_scope layer app;
enum Packet { Slot(Option<Index<limit>>) }
fn build(limit: Int) -> Packet effects {} {
    return Packet.Slot(Option::<Index<limit>>.None);
}
""")
    failure = execute(native, "check", out_of_scope, "--json", fails=True)
    assert b"unknown value limit" in failure.stdout, failure.stdout

    before = work / "before.amber"
    after = work / "after.amber"
    baseline = """module approved_index layer app;
fn read(value: Option<Index<4>>) -> Int effects {} {
    return match value { Some(index) => index, None => 0 };
}
"""
    before.write_text(baseline)
    after.write_text(baseline.replace("Index<4>", "Index<3>"))
    approval = work / "approved.json"
    execute(native, "snapshot", before, approval)
    for host in (native, wasi):
        execute(host, "gate", before, approval)
        gate = execute(host, "gate", after, approval, fails=True)
        assert b"baseline mismatch" in gate.stderr, gate.stderr
        narrowed = json.loads(execute(host, "compare", after, before, fails=True).stdout)
        diagnostic = narrowed["functions"]["read"]["diagnostics"][0]
        assert diagnostic["code"] == "E_STRONGER_PRECONDITION", diagnostic
        assert diagnostic["counterexample"]["arg[0]"] == tagged("Some", "3"), diagnostic
        assert json.loads(execute(host, "compare", before, after).stdout)["compatible"]

    generated = work / "generated.go"
    execute(native, "emit-go", source, generated)
    first = json.loads(execute(native, "validate-go", source, generated, "--strict").stdout)
    assert "a_forward" in first["verified"]
    assert first == json.loads(execute(wasi, "validate-go", source, generated, "--strict").stdout)
    code = generated.read_text(encoding="utf-8")
    original = "func a_forward(a_size amber.Int, a_value amber.Variant) amber.Variant {\nreturn a_value"
    assert original in code
    generated.write_text(code.replace(original, original.replace(
        "return a_value", 'return amber.NewVariant("Option$<Int>", "None")'
    ), 1), encoding="utf-8")
    failure = execute(native, "validate-go", source, generated, "--strict", fails=True)
    assert b"E_GO_EQUIVALENCE" in failure.stderr, failure.stderr

print("Nested Index domains agree across proof, compatibility, IR and AOT")
