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


def invoke(host, *arguments, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, capture_output=True, env=environment, timeout=180)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result.stdout


def parity_program(expected):
    statements = []
    previous = "bit"
    # Inlining each binding repeats its predecessor twice. Every step has an
    # even dividend, so its remainder modulo two is always zero.
    for index in range(13):
        current = f"step{index}"
        statements.append(f"    let {current} = ({previous} + {previous}) % 2;")
        previous = current
    return "\n".join([
        "module repeated layer app;",
        "fn parity(value: String) -> Int effects {}",
        "    requires text.length(value) == 1;",
        f"    ensures result == {expected};",
        "{",
        "    let bit = text.byte(value, 0) % 2;",
        *statements,
        f"    return {previous};",
        "}",
        "",
    ])


with tempfile.TemporaryDirectory(prefix="shared-proof-terms-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "parity.amber"
    source.write_text(parity_program(0), encoding="utf-8")

    certificate = work / "native.proof"
    guest_certificate = work / "preview3.proof"
    for host, output in ((native, certificate), (wasi, guest_certificate)):
        report = json.loads(invoke(host, "certify", source, output))
        assert report["proved"] > 0, report
    assert certificate.read_bytes() == guest_certificate.read_bytes()
    assert json.loads(invoke(wasi, "audit", source, certificate))["certified"] > 0

    source.write_text(parity_program(1), encoding="utf-8")
    diagnostic, = json.loads(invoke(native, "check", source, "--json", fails=True))["diagnostics"]
    assert "obligation failed for parity" in diagnostic["message"], diagnostic
    value = diagnostic["counterexample"]["a_value"]
    raw = value.encode() if isinstance(value, str) else bytes.fromhex(value["bytes"])
    assert len(raw) == 1
    bit = raw[0] % 2
    for _ in range(13):
        bit = (bit + bit) % 2
    assert bit != 1

print("Repeated proof terms certify and produce a concrete counterexample")
