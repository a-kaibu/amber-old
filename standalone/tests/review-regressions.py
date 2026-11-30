import hashlib
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager


amber, wasmtime, component = (str(pathlib.Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, passes=True):
    command = [*host, *(arg.as_posix() if isinstance(arg, pathlib.Path) else arg for arg in args)]
    result = subprocess.run(command, capture_output=True, env=environment, timeout=60)
    assert (result.returncode == 0) == passes, (command, result.stdout, result.stderr)
    return result


def report(host, *args):
    return json.loads(invoke(host, *args).stdout)


unsafe_pre = """module undefined layer domain;
fn main() -> Bool effects {}
    requires 1 / 0 == 1 / 0;
    ensures result == true;
{
    return true;
}
"""

shadowed = """module shadowed layer domain;
type T = Int where self >= 0;
enum Box { Value(T) }
fn unwrap<T>(box: Box) -> T effects {} {
    return match box { Value(value) => value };
}
fn wrong() -> Bool effects {} { return unwrap::<Bool>(Box.Value(42)); }
fn main() -> Bool effects {} { return wrong(); }
"""


def negative(project, source, label, diagnostic, host):
    path = project / f"{label}.amber"
    path.write_text(source, encoding="utf-8", newline="\n")
    checked = invoke(host, "check", path, "--json", passes=False)
    assert diagnostic in checked.stdout, checked.stdout
    proof = project / f"{label}.proof"
    certified = invoke(host, "certify", path, proof, passes=False)
    assert diagnostic in certified.stderr and not proof.exists(), certified.stderr
    old = pathlib.Path("standalone/tests/review-proofs") / f"{label}.json"
    if label in {"precondition", "shadowed"}:
        assert json.loads(old.read_bytes())["subject"] == hashlib.sha256(path.read_bytes()).hexdigest()
        invoke(host, "audit", path, old, passes=False)
    else:
        proof.write_text(json.dumps({
            "format": "amber-proof-ir-v1",
            "subject": hashlib.sha256(path.read_bytes()).hexdigest(),
            "obligations": [],
        }))
        invoke(host, "audit", path, proof, passes=False)
        proof.unlink()
    for options in [[], ["--aot"]]:
        invoke(host, "build", path, *options, "-o", project / "invalid.wasm", passes=False)
        assert not (project / "invalid.wasm").exists()


@contextmanager
def waiting_baseline():
    # Keep a baseline read blocked while the writer owns the project lock.
    if sys.platform != "win32":
        with tempfile.TemporaryDirectory(prefix="amber-barrier-") as directory:
            path = pathlib.Path(directory) / "waiting-baseline"
            os.mkfifo(path)
            yield str(path)
        return

    import ctypes
    from ctypes import wintypes
    from uuid import uuid4

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    create_pipe = kernel.CreateNamedPipeW
    create_pipe.argtypes = [
        wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.DWORD,
        wintypes.DWORD, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID,
    ]
    create_pipe.restype = wintypes.HANDLE
    close_handle = kernel.CloseHandle
    close_handle.argtypes = [wintypes.HANDLE]
    close_handle.restype = wintypes.BOOL
    path = rf"\\.\pipe\amber-review-{uuid4().hex}"
    outbound = 0x00000002
    reject_remote = 0x00000008
    invalid_handle = ctypes.c_void_p(-1).value
    handle = create_pipe(path, outbound, reject_remote, 1, 0, 0, 0, None)
    if handle == invalid_handle:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        yield path
    finally:
        if not close_handle(handle):
            raise ctypes.WinError(ctypes.get_last_error())


def lock_recovery(work):
    project = work / "locking"
    project.mkdir()
    source = project / "counter.amber"
    source.write_text("module counter layer domain;\nfn value() -> Int effects {} { return 4; }\n")
    (project / "counter_test.amber").write_text(
        "test returns_four effects {} { assert value() == 4; }\n"
    )
    baseline = project / "approved"
    invoke(native, "snapshot", source, baseline)
    digest = report(native, "patch", source, "--body-hash", "value")["body_hash"]
    candidate = project / "candidate.json"
    candidate.write_text(json.dumps({
        "function": "value", "expected_body_hash": digest, "body": "{ return 3 + 1; }",
    }))
    lock = project / ".amber-patch.lock"
    rejected = project / "rejected.json"
    rejected.write_text(json.dumps({
        "function": "value", "expected_body_hash": digest, "body": "{ return 5; }",
    }))
    original = source.read_bytes()
    for host in (native, wasi):
        failed = invoke(host, "patch", source, rejected, "--baseline", baseline, "--write", passes=False)
        assert b"E_GATE_TEST" in failed.stderr and source.read_bytes() == original, failed.stderr
        assert not lock.exists()

    with waiting_baseline() as waiting:
        process = subprocess.Popen(
            [*native, "patch", str(source), str(candidate), "--baseline", waiting, "--write"],
            env=environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        try:
            deadline = time.monotonic() + 20
            while not lock.is_file() and process.poll() is None and time.monotonic() < deadline:
                time.sleep(0.01)
            assert process.poll() is None and lock.read_bytes() == b"amber-lock-v2 native\n"
            for host in (native, wasi):
                blocked = invoke(host, "patch", source, candidate, "--baseline", baseline, "--write", passes=False)
                assert b"E_CONCURRENT" in blocked.stderr and lock.exists(), blocked.stderr
        finally:
            if process.poll() is None:
                process.kill()
            process.communicate(timeout=20)
    assert lock.exists(), "expected the killed writer to leave its marker"
    assert source.read_bytes() == original
    invoke(native, "patch", source, candidate, "--baseline", baseline, "--write")
    assert not lock.exists() and "3 + 1" in source.read_text()
    lock.write_text("amber-lock-v2 wasi started=123\n")
    digest = report(native, "patch", source, "--body-hash", "value")["body_hash"]
    candidate.write_text(json.dumps({
        "function": "value", "expected_body_hash": digest, "body": "{ return 2 + 2; }",
    }))
    for host in (native, wasi):
        busy = invoke(host, "patch", source, candidate, "--baseline", baseline, "--write", passes=False)
        assert b"wasi started=123" in busy.stderr and lock.exists(), busy.stderr
    lock.unlink()
    invoke(wasi, "patch", source, candidate, "--baseline", baseline, "--write")
    assert not lock.exists() and "2 + 2" in source.read_text()

    storage = project / "state.json"
    storage_lock = project / "state.json.amber-lock"
    storage_lock.write_bytes(b"amber-lock-v2 native\n")
    arguments = ("run", "examples/verified/storage.amber", "write_and_read",
                 "--args", "[1,25,2]", "--storage", storage)
    assert report(native, *arguments)["result"] == 25
    assert not storage_lock.exists()
    assert report(wasi, *arguments)["result"] == 25
    assert not storage_lock.exists()


def replay_failure(work):
    project = work / "replay"
    project.mkdir()
    source = project / "counter.amber"
    source.write_text("module counter layer domain;\nfn value() -> Int effects {} { return 4; }\n")
    tests = project / "counter_test.amber"
    property_test = """property sign(x: Int) effects {} requires x >= -1 && x <= 1; {
    assert x >= 0;
}
"""
    tests.write_text(property_test)
    recording = project / "failure.json"
    failed = invoke(native, "test", source, "--record", recording, passes=False)
    saved = json.loads(recording.read_bytes())
    assert saved["schema"] == "amber-test-v1" and saved["arguments"] == [-1]
    assert not json.loads(failed.stdout)["ok"]
    guest_recording = project / "preview3-failure.json"
    guest_failure = invoke(wasi, "test", source, "--record", guest_recording, passes=False)
    assert json.loads(guest_recording.read_bytes()) == saved
    assert not json.loads(guest_failure.stdout)["ok"]
    for host in (native, wasi):
        failed = invoke(host, "test", source, "--replay", recording, passes=False)
        replayed = json.loads(failed.stdout)
        result, = replayed["results"]
        assert not replayed["ok"] and result["first_failure"]["seed"] == saved["seed"]
        assert result["arguments"] == saved["arguments"]
    tests.write_text(property_test.replace("assert x >= 0", "assert x >= -1"))
    for host in (native, wasi):
        replayed = report(host, "test", source, "--replay", recording)
        result, = replayed["results"]
        assert replayed["ok"] and result["tested"] == 1
        assert result["arguments"] == saved["arguments"] and result["seed"] == saved["seed"]


with tempfile.TemporaryDirectory(prefix="review-", dir="build") as path:
    work = pathlib.Path(path)
    if work.is_absolute():
        work = work.relative_to(pathlib.Path.cwd())

    for host in (native, wasi):
        negative(work, unsafe_pre, "precondition", b"E_CONTRACT_SAFETY", host)
        negative(work, unsafe_pre.replace("requires", "ensures", 1),
                 "postcondition", b"E_CONTRACT_SAFETY", host)
        negative(work, "module domain layer domain;\ntype Bad = Int where 1 / 0 == 1 / 0;\n",
                 "refinement", b"E_CONTRACT_SAFETY", host)
        negative(work, shadowed, "shadowed", b"expected", host)

    valid = work / "guarded.amber"
    valid.write_text("""module guarded layer domain;
type NonZero = Int where self != 0 && self / self == 1;
type T = Int where self >= 0;
enum Box { Value(T) }
fn choose<T>(box: Box, fallback: T) -> T effects {} {
    return match box { Value(value) => if value >= 0 { fallback } else { fallback } };
}
fn is_nonzero(n: NonZero) -> Bool effects {} ensures result; { return n != 0; }
fn guarded(d: Int) -> Bool effects {}
    requires d > 0;
    requires 1 / d >= 0;
    requires true || 1 / 0 == 0;
    ensures result;
    ensures d / d == 1;
    ensures true || 1 / 0 == 0;
{
    return choose::<Bool>(Box.Value(42), true);
}
fn main() -> Bool effects {} ensures result; { return guarded(2) && is_nonzero(-3); }
""", encoding="utf-8")
    proof = work / "guarded.proof"
    invoke(native, "certify", valid, proof)
    for host in (native, wasi):
        invoke(host, "check", valid)
        invoke(host, "audit", valid, proof)
        assert report(host, "run", valid, "main")["result"] is True
    program = work / ("guarded-native.exe" if sys.platform == "win32" else "guarded-native")
    invoke(native, "build", valid, "--aot", "-o", program)
    invoke([str(program)])
    module = work / "guarded.wasm"
    invoke(wasi, "build", valid, "--aot", "-o", module)
    invoke([wasmtime, "run"], module)

    fault = work / "postcondition-fault.amber"
    fault.write_text("""module faults layer domain;
fn run() -> Bool effects {Storage}
    ensures if state(0) == 0 { 1 / 0 == 1 / 0 } else { true };
{
    let wrote = sim.save(0, 1);
    return true;
}
""")
    for host in (native, wasi):
        assert report(host, "run", fault, "run")["result"] is True
        failed = invoke(host, "run", fault, "run", "--faults", "[1]", passes=False)
        assert b"E_FAULT_CONTRACT" in failed.stderr, failed.stderr

    model = work / "model.amber"
    model.write_text("""module models layer domain;
enum Container { Data(Option<Result<Int, Bool>>, String), Empty }
fn open(value: Option<Int>, result_value: Result<Int, Bool>, item: Container) -> Option<Result<Int, Bool>> effects {}
    requires value == Option::<Int>.Some(3);
    requires result_value == Result::<Int, Bool>.Err(true);
    requires item == Container.Data(Option::<Result<Int, Bool>>.None, "snow");
    ensures true;
{ return Option::<Result<Int, Bool>>.None; }
""", encoding="utf-8")
    for source, name in [(pathlib.Path("examples/verified/outcome.amber"), "credited"), (model, "open")]:
        expected = report(native, "spec-check", source)
        assert report(wasi, "spec-check", source) == expected
        example = expected["functions"][name]["example"]
        assert example["results"][0] != example["results"][1], example
        if name == "open":
            assert example["arguments"] == {
                "value": {"tag": "Some", "values": ["3"]},
                "result_value": {"tag": "Err", "values": [True]},
                "item": {"tag": "Data", "values": ["None", "snow"]},
            }, example

    lock_recovery(work)
    replay_failure(work)

print("Amber review regressions passed")
