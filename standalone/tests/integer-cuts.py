import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
environment = {**os.environ, "PATH": ""}
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"


def invoke(host, *arguments, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


with tempfile.TemporaryDirectory(prefix="integer-cuts-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "parity.amber"
    parity = """module parity layer app;
fn opposite(left: Int, right: Int, shared: Int) -> Bool effects {}
    ensures result;
{
    return shared + 2 * left != -1 || shared + 2 * right != 0;
}
"""
    source.write_text(parity, encoding="utf-8")
    proof = work / "native.proof.json"
    guest_proof = work / "preview3.proof.json"
    cached_proof = work / "cached.proof.json"
    cache = work / "proof-cache"
    for host in (native, wasi):
        assert json.loads(invoke(host, "check", source, "--json").stdout)["ok"]
    report = json.loads(invoke(native, "certify", source, proof, "--cache", cache).stdout)
    assert report["proved"] >= 2 and report["reused"] == 0
    report = json.loads(invoke(wasi, "certify", source, guest_proof).stdout)
    assert report["proved"] >= 2 and report["reused"] == 0
    report = json.loads(invoke(wasi, "certify", source, cached_proof, "--cache", cache).stdout)
    assert report["proved"] == 0 and report["reused"] >= 2
    assert proof.read_bytes() == guest_proof.read_bytes()
    assert proof.read_bytes() == cached_proof.read_bytes()
    invoke(native, "audit", source, guest_proof)
    invoke(wasi, "audit", source, proof)

    def steps(certificate):
        evidence = next(item["evidence"] for item in certificate["obligations"]
                        if item["evidence"]["answer"] == "integer_unsat")
        return next(branch for branch in evidence["contradictions"] if branch["steps"])

    certificate = proof.read_bytes()
    assert len(steps(json.loads(certificate))["steps"]) >= 2
    invalid = work / "invalid.proof.json"
    for field in ("weight", "premise", "conclusion"):
        altered = json.loads(certificate)
        branch = steps(altered)
        if field == "weight":
            branch["steps"][0][0][1] = "-1"
        elif field == "premise":
            branch["steps"][0][0][0] = branch["contradiction"]
        else:
            branch["contradiction"] = 0
        invalid.write_text(json.dumps(altered), encoding="utf-8")
        for host in (native, wasi):
            rejected = invoke(host, "audit", source, invalid, fails=True)
            assert b"E_CERTIFICATE" in rejected.stderr, (field, rejected.stderr)

    executable = work / ("parity.exe" if windows else "parity.elf")
    component = work / "parity.wasm"
    invoke(native, "build", source, "--aot", "--target", target, "-o", executable)
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", component)
    for arguments in [(0, 0, -1), (0, 0, 0), (2**100, -2**100, 2**101)]:
        request = json.dumps({"function": "opposite", "args": arguments}).encode()
        assert json.loads(invoke([str(executable.resolve())], request=request).stdout) is True
        assert json.loads(invoke([wasmtime, "run", str(component.resolve())], request=request).stdout) is True

    # Both premises can hold once they require the same parity.
    source.write_text(parity.replace("shared + 2 * right != 0", "shared + 2 * right != -1"),
                      encoding="utf-8")
    for host in (native, wasi):
        rejected = invoke(host, "check", source, "--json", fails=True)
        diagnostic, = json.loads(rejected.stdout)["diagnostics"]
        assert (witness := diagnostic.get("counterexample")) is not None, diagnostic
        assert witness["a_shared"] + 2 * witness["a_left"] == -1
        assert witness["a_shared"] + 2 * witness["a_right"] == -1

print("Integer cuts certify parity contradictions, share proofs across hosts and reject forged evidence")
