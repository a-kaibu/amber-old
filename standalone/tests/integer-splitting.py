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


def invoke(host, *arguments, request=None, fails=False, timeout=90):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=timeout)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


program = """module splitting layer app;
fn guard(x0: Int, x1: Int, x2: Int, x3: Int, x4: Int) -> Bool effects {}
    requires x0 >= -4 && x0 <= 4 && x1 >= -4 && x1 <= 4
        && x2 >= -4 && x2 <= 4 && x3 >= -4 && x3 <= 4 && x4 >= -4 && x4 <= 4;
    ensures result;
{
    return !((-3*x1 + x2 + 3*x3 + 2*x4 == 5)
        && (-3*x0 + x1 - x4 == 4)
        && (-3*x1 - x2 - x3 + 3*x4 <= 0)
        && (3*x0 + x1 - x2 - 3*x3 <= 6)
        && (x1 + 3*x3 <= -4)
        && (-x0 + 3*x1 + 2*x2 - x3 - x4 <= 0));
}
"""


def split_node(certificate):
    for obligation in certificate["obligations"]:
        evidence = obligation["evidence"]
        if evidence["answer"] == "split_unsat":
            return next(case for case in evidence["contradictions"] if case["kind"] == "split")
    raise AssertionError("missing integer split evidence")


with tempfile.TemporaryDirectory(prefix="integer-splitting-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "guard.amber"
    source.write_text(program, encoding="utf-8")
    certificate = work / "native.proof"
    guest_certificate = work / "preview3.proof"
    cached = work / "cache.proof"
    cache = work / "proof-cache"
    invoke(native, "certify", source, certificate, "--cache", cache)
    invoke(wasi, "certify", source, guest_certificate)
    assert json.loads(invoke(wasi, "certify", source, cached, "--cache", cache).stdout)["reused"] >= 2
    assert certificate.read_bytes() == guest_certificate.read_bytes() == cached.read_bytes()
    invoke(native, "audit", source, guest_certificate)
    invoke(wasi, "audit", source, certificate)

    invalid = work / "invalid.proof"
    for alteration in ("variable", "midpoint", "child"):
        document = json.loads(certificate.read_bytes())
        split = split_node(document)
        if alteration == "variable":
            split["variable"] = "unknown_symbol"
        elif alteration == "midpoint":
            split["midpoint"] = "00"
        else:
            split["above"] = split["at_most"]
        invalid.write_text(json.dumps(document), encoding="utf-8")
        for host in (native, wasi):
            assert b"E_CERTIFICATE" in invoke(host, "audit", source, invalid, fails=True).stderr

    executable = work / ("guard.exe" if windows else "guard.elf")
    wasm = work / "guard.wasm"
    invoke(native, "build", source, "--aot", "--target", target, "-o", executable)
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", wasm)
    args = [-1, -3, 1, 1, -4]
    request = json.dumps({"function": "guard", "args": args}).encode()
    for compiler, app in (
        (native, [str(executable.resolve())]),
        (wasi, [wasmtime, "run", str(wasm.resolve())]),
    ):
        assert json.loads(invoke(app, request=request).stdout) is True
        result = invoke(compiler, "run", source, "guard", "--args", json.dumps(args))
        assert json.loads(result.stdout)["result"] is True

    source.write_text(program.replace("x1 + 3*x3 <= -4", "x1 + 3*x3 <= 0"), encoding="utf-8")
    for host in (native, wasi):
        result = invoke(host, "check", source, "--json", fails=True)
        diagnostic, = json.loads(result.stdout)["diagnostics"]
        assert diagnostic["counterexample"] == {f"a_x{i}": value for i, value in enumerate(args)}
        invoke(host, "certify", source, invalid, fails=True)

    # The extra disjunction gives two paths with the same arithmetic conflict.
    reusable = (program
                .replace("x4: Int) -> Bool", "x4: Int, left: Bool, right: Bool) -> Bool")
                .replace("2*x2 - x3 - x4 <= 0));", "2*x2 - x3 - x4 <= 0) && (left || right));"))
    assert reusable != program
    source.write_text(reusable, encoding="utf-8")
    invoke(native, "certify", source, certificate)
    invoke(wasi, "certify", source, guest_certificate)
    assert certificate.read_bytes() == guest_certificate.read_bytes()
    invoke(native, "audit", source, guest_certificate)
    invoke(wasi, "audit", source, certificate)
    document = json.loads(certificate.read_bytes())
    cases = next(item["evidence"]["contradictions"] for item in document["obligations"]
                 if item["evidence"]["answer"] == "split_unsat")
    index, case = next((index, case) for index, case in enumerate(cases)
                       if case["kind"] == "reuse")
    assert case["source"] != index and cases[case["source"]]["kind"] != "reuse"
    case["source"] = index
    invalid.write_text(json.dumps(document), encoding="utf-8")
    for host in (native, wasi):
        assert b"E_CERTIFICATE" in invoke(host, "audit", source, invalid, fails=True).stderr

    codec = work / "codec"
    codec.mkdir()
    (codec / "policy.json").write_text(json.dumps({
        "stdlib": ["base64"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    (codec / "codec.amber").write_text("""module codec layer app;
fn roundtrip(value: String) -> Option<String> effects {}
    requires text.length(value) <= 1;
    ensures result == Option::<String>.Some(value);
{
    return base64.decode_block(base64.encode_block(value));
}
""", encoding="utf-8")
    proof = work / "codec.proof"
    invoke(native, "certify", codec, proof, timeout=180)
    invoke(wasi, "audit", codec, proof, timeout=180)

print("Integer splits recover witnesses and certify empty and one-byte Base64 round trips")
