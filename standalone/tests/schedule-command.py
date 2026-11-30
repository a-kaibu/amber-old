import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = sys.argv[1:4]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]


def run(command, *options, request=None, error=None):
    result = subprocess.run(
        [*command, *map(str, options)],
        input=json.dumps(request).encode() if request is not None else None,
        capture_output=True, timeout=60, env={**os.environ, "PATH": ""},
    )
    if error:
        assert result.returncode != 0 and error.encode() in result.stderr and not result.stdout, result
    else:
        assert result.returncode == 0, result
    return result.stdout


def build(source, entry, work):
    for target in ("x86_64-linux", "wasm32-wasip3"):
        product, alternate = work / target, work / "cross"
        flags = ("--aot", "--entry", entry, "--target", target)
        run(native, "build", source, *flags, "-o", product)
        run(wasi, "build", source, *flags, "-o", alternate)
        assert product.read_bytes() == alternate.read_bytes()
        assert b"amber-application-v1" not in product.read_bytes()
        assert b"amber-ir-v1" not in product.read_bytes()
    return ([work / "x86_64-linux"], [wasmtime, "run", "--dir", ".", work / "wasm32-wasip3"])


with tempfile.TemporaryDirectory(prefix="schedule-command-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    billing = Path("examples/billing")
    oracle = [work / "ordinary"]
    run(native, "build", billing, "--target", "x86_64-linux", "-o", *oracle)
    record, state = work / "trace.json", work / "state.json"

    for function, seeds, faults in (
        ("racy_receipts", range(1, 13), None),
        ("safe_receipts", range(1, 101), [1]),
    ):
        entry = f"concurrency.{function}"
        commands = build(billing, entry, work)
        outcomes = set()
        for seed in seeds:
            message = dict(function=entry, trace=True, seed=seed, faults=faults)
            expected = run(oracle, request=message)
            outcomes.add(json.loads(expected)["result"])
            for command in commands:
                assert run(command, request=message) == expected, message
        assert outcomes == ({True} if faults else {True, False})

        # Entrypoint words are small here, but storage and intermediate integers
        # are unbounded. A recording must also work without the storage file.
        for before in (2**63 - 1, 2**160 + 2**64):
            initial = json.dumps(
                {"format": "amber-storage-v1", "entries": [["1", str(before)]]}
            ).encode()
            message = dict(function=entry, trace=True, seed=2, faults=faults)
            state.write_bytes(initial)
            expected = run(oracle, "--storage", state, request=message)
            snapshot = state.read_bytes()
            record.write_bytes(expected)
            for command in commands:
                state.write_bytes(initial)
                assert run(command, "--storage", state, request=message) == expected
                assert state.read_bytes() == snapshot
                assert run(command, "--replay", record, request=dict(function=entry, trace=True)) == expected
            modified = json.loads(expected)
            next(trace for trace in modified["trace"] if trace["call"] == "sim.schedule")["value"] ^= 1
            record.write_text(json.dumps(modified))
            for command in commands:
                run(command, "--replay", record, request=message, error="E_REPLAY_MISMATCH")

    source = work / "nested.amber"
    source.write_text("""module nested layer app;
type Small = Int where self >= 0 && self <= 100;
fn main(amount: Small) -> Pair<Option<Int>, Int> effects {Schedule, Storage, Process} {
    let captured = amount + 1;
    let stored = sim.put_local(1, 0, captured * 340282366920938463463374607431768211456);
    return parallel {
        let nested = parallel {
            return sim.get_local(1, 0);
        } and {
            return sim.get_local(1, 1);
        };
        return match nested {
            Both(value, missing) => match missing {
                None => value,
                Some(ignored) => Option::<Int>.None,
            },
        };
    } and {
        let absent = sim.get_local(1, 2);
        return match absent {
            None => (-captured * 340282366920938463463374607431768211456) / -3,
            Some(value) => value,
        };
    };
}
""")
    run(native, "build", source, "--target", "x86_64-linux", "-o", *oracle)
    commands = build(source, "main", work)
    for seed in (1, 2, 739):
        message = dict(function="main", args=[42], trace=True, seed=seed)
        expected = run(oracle, request=message)
        trace = json.loads(expected)
        assert {item["arguments"][0] for item in trace["trace"] if item["call"] == "sim.schedule"} == {0, 1}
        assert "Some" in json.dumps(trace["result"])
        record.write_bytes(expected)
        for command in commands:
            assert run(command, request=message) == expected
            assert run(command, "--replay", record, request=message) == expected

print("Static Linux and WASI Preview 3 agree with the verified scheduler, snapshots, and replay")