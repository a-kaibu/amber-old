import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time


amber, wasmtime, component = sys.argv[1:4]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]


def run(command, *arguments, request=None, error=None):
    response = subprocess.run(
        [*command, *map(str, arguments)],
        input=json.dumps(request).encode() if request is not None else None,
        capture_output=True, timeout=60, env={**os.environ, "PATH": ""},
    )
    if error:
        assert response.returncode != 0 and error.encode() in response.stderr and not response.stdout, response
    else:
        assert response.returncode == 0, response
    return response.stdout


def call(name, *args, **fields):
    return dict(function=name, args=args, trace=True, **fields)


with tempfile.TemporaryDirectory(prefix="wasi-command-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    product = work / "application.wasm"
    alternate = work / "alternate.wasm"
    command = [wasmtime, "run", "--dir", ".", product]
    source = work / "subtraction.amber"
    source.write_text("""module subtraction layer app;
type Balance = Int where self >= 0 && self <= 1000;
fn main(balance: Balance, amount: Int) -> Int effects {}
    requires amount >= 0 && amount <= balance;
{ return balance - amount; }
""")
    run(native, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", product)
    run(wasi, "build", source, "--aot", "--target", "wasm32-wasi", "-o", alternate)
    assert product.read_bytes() == alternate.read_bytes()
    assert product.read_bytes().startswith(b"\x00asm\x0d\x00\x01\x00")
    assert b"amber-application-v1" not in product.read_bytes()
    assert b"amber-ir-v1" not in product.read_bytes()
    assert b"wasi:sockets" not in product.read_bytes()
    assert json.loads(run(command, request=call("main", 100, 25))) == {
        "result": 75, "seed": 1, "trace": [],
    }
    run(command, request=call("main", 20, 25), error="E_PRECONDITION")
    run(command, request=call("main", 100, "25"), error="E_INPUT")

    source.write_text("""module wide_guard layer app;
type Word = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
fn main(left: Word, right: Word) -> Int effects {}
    requires left - right <= 18446744073709551614;
{ return left; }
""")
    run(native, "build", source, "--aot", "--target", "wasm32-wasip3", "-o", product)
    assert json.loads(run(command, request=call("main", 2**63 - 1, -2**63 + 1)))["result"] == 2**63 - 1
    run(command, request=call("main", 2**63 - 1, -2**63), error="E_PRECONDITION")

    billing = work / "billing"
    shutil.copytree("examples/billing", billing)
    (billing / "command.amber").write_text("""module command layer application;
fn attempt(balance: ledger.Balance, amount: ledger.Amount) -> checkout.Payment effects {Clock, Random}
    requires balance <= 9223372036854775807 && amount <= 9223372036854775807;
{ return checkout.attempt(balance, amount); }
""")
    entry = ("--aot", "--entry", "command.attempt", "--target", "wasm32-wasip3")
    run(native, "build", billing, *entry, "-o", product)
    run(wasi, "build", billing, *entry, "-o", alternate)
    assert product.read_bytes() == alternate.read_bytes()
    assert b"amber-application-v1" not in alternate.read_bytes()
    ordinary = [work / "billing-oracle"]
    run(native, "build", billing, "--target", "x86_64-linux", "-o", *ordinary)
    for args in [(100, 25), (20, 25), (2**63 - 1, 1), (0, 1)]:
        message = call("command.attempt", *args, seed=37)
        assert run(command, request=message) == run(ordinary, request=message)
    record = work / "record.json"
    message = call("command.attempt", 100, 25, seed=37)
    start = max(1700000000, int(time.time()))
    recorded = run(command, "--wall-clock", "--system-random", request=message)
    end = max(1700000000, int(time.time()))
    trace = json.loads(recorded)
    assert trace["clock"] == "wall" and trace["random"] == "system"
    assert start <= trace["trace"][0]["value"] <= end
    assert 0 <= trace["trace"][1]["value"] < 100
    record.write_bytes(recorded)
    assert run(ordinary, "--replay", record, request=message) == recorded
    recorded = run(ordinary, "--wall-clock", "--system-random", request=message)
    record.write_bytes(recorded)
    assert run(command, "--replay", record, request=message) == recorded
    altered = json.loads(recorded)
    altered["result"]["values"][0]["values"][0] = 76
    record.write_text(json.dumps(altered))
    run(command, "--replay", record, request=message, error="E_REPLAY_MISMATCH")

    source.write_text("""module stock layer app;
type Key = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
type Quantity = Int where self > 0 && self <= 1000;
fn reserve(key: Key, amount: Quantity) -> Bool effects {Storage}
    requires state(key) >= amount;
    ensures if result { state(key) == old_state(key) - amount } else { state(key) == old_state(key) };
{
    let available = sim.load(key);
    return if available >= amount { sim.save(key, available - amount) } else { false };
}
""")
    run(native, "build", source, "--aot", "--entry", "reserve", "--target", "wasm32-wasip3", "-o", product)
    run(native, "build", source, "--target", "x86_64-linux", "-o", *ordinary)
    initial = b'{"format":"amber-storage-v1","entries":[["-4","75"]]}\n'
    state = work / "state.json"
    baseline = work / "oracle.json"
    for faults in (None, [1]):
        state.write_bytes(initial)
        baseline.write_bytes(initial)
        message = call("reserve", -4, 25, faults=faults)
        actual = run(command, "--storage", state, request=message)
        assert actual == run(ordinary, "--storage", baseline, request=message)
        assert state.read_bytes() == baseline.read_bytes()
        assert json.loads(actual)["result"] == (faults is None)
        record.write_bytes(actual)
        assert run(command, "--replay", record, request=message) == actual
    before = state.read_bytes()
    run(command, "--storage", state, request=call("reserve", -4, 76), error="E_PRECONDITION")
    assert state.read_bytes() == before and not Path(str(state) + ".amber-lock").exists()

print("WASI Preview 3 ran compiled Amber JSON commands with checked effects and matching traces")
