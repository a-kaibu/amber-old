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


def invoke(host, *args, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=180)
    assert (result.returncode != 0) == fails, (command, result.stdout[:400], result.stderr[:800])
    return result


def conjunction(terms):
    if len(terms) == 1:
        return terms[0]
    middle = len(terms) // 2
    return f"({conjunction(terms[:middle])} && {conjunction(terms[middle:])})"


flags = [f"p{i}" for i in range(1001)]
parameters = ", ".join(f"{flag}: Bool" for flag in flags)
sparse = f"""module bools layer domain;
fn select({parameters}) -> Bool effects {{}}
  requires p0;
  ensures result == p1000;
{{
  return p0 && p1000;
}}
"""
dense = sparse.replace("requires p0;", f"requires {conjunction(flags)};").replace(
    "ensures result == p1000;", "ensures result == true;"
)

with tempfile.TemporaryDirectory(prefix="proof-boolean-domain-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "bools.amber"
    proof = work / "proof.json"
    other_proof = work / "other-proof.json"
    source.write_text(sparse, encoding="utf-8")
    for producer, consumer, certificate in ((native, wasi, proof), (wasi, native, other_proof)):
        proved = json.loads(invoke(producer, "certify", source, certificate).stdout)["proved"]
        assert proved > 0
        assert json.loads(invoke(consumer, "audit", source, certificate).stdout)["certified"] == proved
    assert proof.read_bytes() == other_proof.read_bytes()

    output = work / "application.wasm"
    invoke(wasi, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", output)
    app = [wasmtime, "run", str(output.resolve())]
    for last in (False, True):
        args = [True, *([False] * 999), last]
        request = json.dumps({"function": "select", "args": args}).encode()
        assert json.loads(invoke(app, request=request).stdout) is last

    source.write_text(dense, encoding="utf-8")
    assert json.loads(invoke(native, "check", source, "--json").stdout)["ok"]

    source.write_text(sparse.replace("return p0 && p1000;", "return p0;"), encoding="utf-8")
    for host in (native, wasi):
        diagnostic, = json.loads(invoke(host, "check", source, "--json", fails=True).stdout)["diagnostics"]
        witness = diagnostic["counterexample"]
        assert witness["a_p0"] is True and witness["a_p1000"] is False
        assert type(witness["a_p1"]) is bool
        failure = invoke(host, "certify", source, work / "invalid.json", fails=True)
        assert b"contract or call obligation failed" in failure.stderr
        failure = invoke(host, "audit", source, proof, fails=True)
        assert b"E_CERTIFICATE_BINDING" in failure.stderr

print("Boolean domains verify, audit and retain counterexamples for 1,001 parameters.")
