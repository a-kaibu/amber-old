import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
source = Path("standalone/tests/storage-equivalence.amber")
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, fails=False):
    result = subprocess.run(
        [*host, *map(str, args)], capture_output=True, env=environment, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


def edit_function(code, name, before, after):
    start = code.index(f"func a_{name}(")
    end = code.index("\n}\n", start)
    body = code[start:end]
    assert body.count(before) == 1, (name, before, body)
    return code[:start] + body.replace(before, after) + code[end:]


changes = [
    (
        "needs_success",
        "a_require_value(amber_storage, a_key, a_value)",
        'a_require_value(amber_storage, a_key, amber.Add(a_value, amber.Integer("1")))',
    ),
    (
        "handles_failure",
        "return a_require_value(amber_storage, a_key, a_before)",
        "return a_require_value(amber_storage, a_key, a_after)",
    ),
    (
        "checks_merged_state",
        "a_require_value(amber_storage, a_key, a_target)",
        'a_require_value(amber_storage, a_key, amber.Add(a_target, amber.Integer("1")))',
    ),
    (
        "preserves_other_key",
        "a_require_value(amber_storage, a_other, a_before)",
        "a_require_value(amber_storage, a_key, a_before)",
    ),
]

with tempfile.TemporaryDirectory(prefix="storage-equivalence-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    baseline = work / "baseline.go"
    other = work / "from-preview3.go"
    invoke(native, "emit-go", source, baseline)
    invoke(wasi, "emit-go", source, other)
    assert baseline.read_bytes() == other.read_bytes()
    code = baseline.read_text(encoding="utf-8")

    # Preserve the call's input in both fault outcomes by selecting it first.
    equivalent = edit_function(
        code, "handles_failure",
        "return func() amber.Bool { if a_wrote { return a_require_value(amber_storage, a_key, a_after) }; "
        "return a_require_value(amber_storage, a_key, a_before) }()",
        "a_expected := func() amber.Int { if a_wrote { return a_after }; return a_before }()\n"
        "return a_require_value(amber_storage, a_key, a_expected)",
    )
    # This entry has a generated guard that excludes fault plans.
    equivalent = edit_function(
        equivalent, "needs_success",
        "return a_require_value(amber_storage, a_key, a_value)",
        "return func() amber.Bool { if a_wrote { return a_require_value(amber_storage, a_key, a_value) }; "
        "return false }()",
    )
    candidate = work / "candidate.go"
    candidate.write_text(equivalent, encoding="utf-8")
    expected = {
        "a_checks_merged_state", "a_handles_failure", "a_needs_success", "a_preserves_other_key",
        "a_put_key", "a_read_before_call", "a_reads_after_argument", "a_require_value",
    }
    for compiler in (native, wasi):
        for name in (baseline, candidate):
            report = json.loads(invoke(compiler, "validate-go", source, name, "--strict").stdout)
            assert set(report["verified"]) == expected and not report["unverified"], report

    # Each mutation preserves the observable return expression and the ordered effects.
    for name, before, after in changes:
        candidate.write_text(edit_function(code, name, before, after), encoding="utf-8")
        for compiler in (native, wasi):
            rejected = invoke(compiler, "validate-go", source, candidate, "--strict", fails=True)
            assert b"E_GO_EQUIVALENCE" in rejected.stderr and f"a_{name}".encode() in rejected.stderr
            if name == "handles_failure":
                assert b"() Bool false)" in rejected.stderr, rejected.stderr

    for compiler in (native, wasi):
        run = invoke(
            compiler, "run", source, "handles_failure", "--args", "[7,0,9]", "--faults", '{"write":[1]}',
        )
        trace = json.loads(run.stdout)
        assert trace["result"] is True
        assert trace["trace"] == [{"call": "sim.save", "arguments": [7, 9], "value": False}]
        blocked = invoke(
            compiler, "run", source, "needs_success", "--args", "[7,9]", "--faults", '{"write":[1]}', fails=True,
        )
        assert b"E_FAULT_CONTRACT" in blocked.stderr

print("Go equivalence respects call-entry storage, write faults and merged branches")
