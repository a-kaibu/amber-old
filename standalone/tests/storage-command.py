import fcntl
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


amber = sys.argv[1]
native = [amber]
if sys.argv[2] == "--native-only":
    target = ("--target", sys.argv[3])
    wasi = None
else:
    wasmtime, component = sys.argv[2:4]
    target = ("--target", "x86_64-linux")
    wasi = [wasmtime, "run", "--dir", ".", component]


def run(command, *arguments, request=None, error=None):
    result = subprocess.run(
        [*command, *map(str, arguments)],
        input=json.dumps(request).encode() if request is not None else None,
        capture_output=True, timeout=60, env={**os.environ, "PATH": ""},
    )
    if error:
        assert result.returncode != 0 and error.encode() in result.stderr and not result.stdout, result
    else:
        assert result.returncode == 0, result
    return result.stdout


def request(function, *args, **fields):
    return dict(function=function, args=args, trace=True, seed=23, **fields)


with (
    tempfile.TemporaryDirectory(prefix="storage-command-", dir="build") as directory,
    tempfile.TemporaryDirectory(prefix="storage-state-") as state_directory,
):
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    inventory = work / "inventory"
    shutil.copytree("examples/verified/inventory", inventory)
    source = inventory / "inventory.amber"
    source.write_text(source.read_text().replace("private fn checkout(", "fn checkout("))
    alternate = work / "alternate"
    machine = work / "checkout"
    inventory_oracle = work / "inventory-oracle"
    entry = ("--aot", "--entry", "inventory.checkout", *target)
    run(native, "build", inventory, *entry, "-o", machine)
    if wasi:
        run(wasi, "build", inventory, *entry, "-o", alternate)
        assert machine.read_bytes() == alternate.read_bytes()
    assert b"amber-application-v1" not in machine.read_bytes()
    run(native, "build", inventory, *target, "-o", inventory_oracle)
    for plan, outcome, writes in [(None, True, 2), ([1], False, 1), ({"write": [2]}, True, 3),
                                  ([3, 2], False, 3), ({"write": [4294967295]}, True, 2)]:
        message = request("inventory.checkout", faults=plan)
        answer = run([machine], request=message)
        assert answer == run([inventory_oracle], request=message)
        record = json.loads(answer)
        assert record["result"] is outcome and len(record["trace"]) == writes

    for plan in ([0], [1, 1], [-1], [4294967296], {"write": [2], "write-bis": []}):
        run([machine], request=request("inventory.checkout", faults=plan), error="E_FAULT_PLAN")

    source = work / "commands.amber"
    source.write_text("""module storage_commands layer app;
type Word = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
fn write(key: Word, value: Word) -> Bool effects {Storage} { return sim.save(key, value); }
fn read(key: Word) -> Int effects {Storage} { return sim.load(key); }
fn write_and_read(key: Word, value: Word) -> Int effects {Storage}
    ensures result == value;
{
    let saved = sim.save(key, value);
    return sim.load(key);
}
""")
    products = {name: [work / name] for name in ("read", "write", "write_and_read")}
    for name, product in products.items():
        run(native, "build", source, "--aot", "--entry", name, *target, "-o", *product)
    oracle = work / "oracle"
    run(native, "build", source, *target, "-o", oracle)
    reader, writer, guaranteed = (products[name] for name in ("read", "write", "write_and_read"))
    state = Path(state_directory) / "state.json"
    marker = Path(str(state) + ".amber-lock")
    kernel = Path(str(marker) + ".native")
    options = ("--storage", state)
    run([oracle], *options, request=request("write", -11, 34))
    run([oracle], *options, request=request("write", 0, 9223372036854775807))
    state.chmod(0o640)
    raw = state.read_bytes()
    notice = request("read", -11)
    recorded = run(reader, *options, request=notice)
    assert recorded == run([oracle], *options, request=notice)
    assert json.loads(recorded)["initial_storage"] == [["-11", "34"]]
    capture = work / "capture.json"
    capture.write_bytes(recorded)
    assert run([oracle], "--replay", capture, request=notice) == recorded
    assert run(reader, "--replay", capture, request=notice) == recorded
    run(reader, *options, "--replay", capture, request=notice, error="E_STORAGE")
    run(reader, "--replay", capture, request=request("read", 11), error="E_REPLAY_MISMATCH")
    bumped = json.loads(recorded)
    bumped["initial_storage"].append(["0", "99"])
    capture.write_text(json.dumps(bumped))
    run(reader, "--replay", capture, request=notice, error="E_REPLAY_MISMATCH")
    bumped = json.loads(recorded)
    bumped["initial_storage"][0][1] = "35"
    capture.write_text(json.dumps(bumped))
    run(reader, "--replay", capture, request=notice, error="E_REPLAY_MISMATCH")
    assert state.read_bytes() == raw

    retry = request("inventory.checkout", faults=[2])
    failure = run([inventory_oracle], request=retry)
    capture.write_bytes(failure)
    assert run([machine], "--replay", capture, request=request("inventory.checkout")) == failure
    assert run([machine], "--replay", capture, request=retry) == failure
    run([machine], "--replay", capture, request=request("inventory.checkout", faults=[]),
        error="E_REPLAY_MISMATCH")
    bumped = json.loads(failure)
    bumped["trace"][1]["arguments"][1] += 1
    capture.write_text(json.dumps(bumped))
    run([machine], "--replay", capture, request=retry, error="E_REPLAY_MISMATCH")

    inode = state.stat().st_ino
    run(writer, *options, request=request("write", -11, 34))
    assert state.stat().st_ino == inode
    run(writer, *options, request=request("write", -11, 0, faults=[1]))
    assert state.read_bytes() == raw
    run(guaranteed, *options, request=request("write_and_read", -11, 900, faults=[1]),
        error="E_FAULT_CONTRACT")
    assert state.read_bytes() == raw and not marker.exists()
    change = run(guaranteed, *options, request=request("write_and_read", -11, -9223372036854775808))
    assert json.loads(change)["result"] == -9223372036854775808
    assert "initial_storage" not in json.loads(change)
    assert run(reader, *options, request=notice) == run([oracle], *options, request=notice)
    run(writer, *options, request=request("write", -11, 0))
    assert state.read_bytes() == b'{"format":"amber-storage-v1","entries":[["0","9223372036854775807"]]}\n'
    assert state.stat().st_mode & 0o777 == 0o640

    marker.write_text("amber-lock-v2 native\n")
    with kernel.open("r+") as active:
        fcntl.flock(active, fcntl.LOCK_EX | fcntl.LOCK_NB)
        run(writer, *options, request=request("write", 1, 3), error="E_CONCURRENT")
        run([oracle], *options, request=request("write", 1, 3), error="E_CONCURRENT")
        assert marker.read_text() == "amber-lock-v2 native\n"
    run(writer, *options, request=request("write", 1, 3))
    assert not marker.exists()
    marker.write_text("amber-lock-v2 wasi started=1\n")
    run(writer, *options, request=request("write", 1, 4), error="E_CONCURRENT")
    assert marker.read_text() == "amber-lock-v2 wasi started=1\n"
    marker.unlink()

    for invalid in ([["1", "9223372036854775808"]], [["-0", "1"]], [["1", "0"], ["1", "2"]]):
        state.write_text(json.dumps(dict(entries=invalid, format="amber-storage-v1")))
        raw = state.read_bytes()
        run(writer, *options, request=request("write", 2, 3), error="E_STORAGE")
        assert state.read_bytes() == raw and not marker.exists()

    entries = [[str(key), str(key + 501)] for key in range(-250, 251)]
    state.write_text(json.dumps(dict(entries=entries, format="amber-storage-v1")))
    update = request("write", -31, -4321)
    run(writer, *options, request=update)
    entries[-31 + 250][1] = "-4321"
    assert json.loads(state.read_bytes())["entries"] == entries
    link = state.with_name("symlink.json")
    link.symlink_to(state.name)
    run(writer, "--storage", link, request=update, error="E_STORAGE")
    assert link.is_symlink() and json.loads(state.read_bytes())["entries"] == entries

    source.write_text("""module storage_contracts layer app;
type Word = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
type Small = Int where self >= -1000 && self <= 1000;
type Quantity = Int where self > 0 && self <= 1000;

fn set_if_available(key: Word, amount: Word, bypass: Word) -> Bool effects {Storage}
    requires bypass == 1 || state(key) >= amount;
{ return sim.save(key, amount); }

private fn observe(key: Word) -> Bool effects {Storage}
    requires state(key) == old_state(key);
{ return true; }

fn call_observe(key: Word) -> Bool effects {Storage}
{ return observe(key); }

fn write_then_observe(key: Word, amount: Word) -> Bool effects {Storage}
{
    let saved = sim.save(key, amount);
    return observe(key);
}

fn bounded_division(key: Small, divisor: Int) -> Bool effects {Storage}
    requires divisor > 0 && divisor <= 32;
    requires state(key + 1 / divisor) >= 0;
{ return true; }

fn short_circuit(key: Small, divisor: Small) -> Bool effects {Storage}
    requires divisor == 0 || state(key + 1 / divisor) >= 0;
{ return true; }

fn reserve(key: Word, amount: Quantity) -> Bool effects {Storage}
    requires state(key) >= amount;
    ensures if result { state(key) == old_state(key) - amount } else { state(key) == old_state(key) };
{
    let available = sim.load(key);
    return if available >= amount { sim.save(key, available - amount) } else { false };
}
""")
    contract_entries = (
        "set_if_available", "call_observe", "write_then_observe",
        "bounded_division", "short_circuit", "reserve",
    )
    commands = {name: [work / name] for name in contract_entries}
    for name, product in commands.items():
        run(native, "build", source, "--aot", "--entry", name, *target, "-o", *product)
    if wasi:
        run(wasi, "build", source, "--aot", "--entry", "set_if_available", *target, "-o", alternate)
        assert commands["set_if_available"][0].read_bytes() == alternate.read_bytes()
    run(native, "build", source, *target, "-o", oracle)

    before = b'{"format":"amber-storage-v1","entries":[["-11","75"],["1","20"]]}\n'
    for name, params, observed, faults in [
        ("set_if_available", (-11, 19, 0), [["-11", "75"]], None),
        ("set_if_available", (-11, 76, 1), None, None),
        ("call_observe", (-11,), [["-11", "75"]], None),
        ("write_then_observe", (-11, 55), None, None),
        ("bounded_division", (1, 2), [["1", "20"]], None),
        ("short_circuit", (1, 0), None, None),
        ("short_circuit", (2, -1), [["1", "20"]], None),
        ("reserve", (1, 11), [["1", "20"]], None),
        ("reserve", (1, 11), [["1", "20"]], [1]),
    ]:
        state.write_bytes(before)
        message = request(name, *params, faults=faults)
        actual = run(commands[name], *options, request=message)
        updated = state.read_bytes()
        state.write_bytes(before)
        assert actual == run([oracle], *options, request=message)
        assert updated == state.read_bytes()
        assert json.loads(actual).get("initial_storage") == observed
        capture.write_bytes(actual)
        assert run(commands[name], "--replay", capture, request=message) == actual

    for message in (
        request("set_if_available", -11, 76, 0),
        request("bounded_division", -11, 0),
        request("reserve", 1, 21),
    ):
        state.write_bytes(before)
        run(commands[message["function"]], *options, request=message, error="E_PRECONDITION")
        run([oracle], *options, request=message, error="E_PRECONDITION")
        assert state.read_bytes() == before and not marker.exists()

print("Amber AOT storage matched the verified runtime, including faults, snapshots and ownership")
