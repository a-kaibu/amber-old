import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


amber, wasmtime, component, *node_path = sys.argv[1:]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
node = node_path[0] if node_path else shutil.which("node")
assert node, "Node is required to execute the browser output"


def run(command, *options, data=None, error=None):
    result = subprocess.run(
        [*map(str, command), *map(str, options)], input=data,
        env={**os.environ, "PATH": ""}, capture_output=True, timeout=180,
    )
    if error:
        assert result.returncode and error.encode() in result.stderr and not result.stdout, result
    else:
        assert result.returncode == 0, result
    return result.stdout


def variant(tag, *fields):
    return {"tag": tag, "values": list(fields)}


def request(function, arguments, **options):
    return json.dumps({"function": function, "args": arguments, **options}).encode()


with tempfile.TemporaryDirectory(prefix="application-commands-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    targets = [
        "x86_64-linux", "aarch64-linux", "x86_64-windows", "aarch64-windows",
        "aarch64-macos", "wasm32-wasip3", "wasm32-browser",
    ]
    flags = [option for target in targets for option in ("--target", target)]
    project = "examples/billing"
    products, cross = work / "products", work / "cross"
    run(native, "build", project, *flags, "--out-dir", products)
    run(wasi, "build", project, "--aot", *flags, "--out-dir", cross)
    assert len(list(products.iterdir())) == len(targets)
    for product in products.iterdir():
        binary = product.read_bytes()
        assert b"amber-application-v1" not in binary
        assert binary == (cross / product.name).read_bytes()

    programs = [
        [products / "x86_64-linux"],
        [wasmtime, "run", "--dir", ".", products / "wasm32-wasip3.wasm"],
        [node, "standalone/tests/browser-command.mjs", products / "wasm32-browser.wasm"],
    ]
    issued = variant("Issued", 75, 1700000000, 23)
    paid = variant("Paid", issued)
    cases = [
        ("adapter.default_limit", []),
        ("adapter.count_flags", [2**64 - 1]),
        ("adapter.enabled_flags", [9]),
        ("ledger.debit", [100, 25]),
        ("ledger.status", [10, 25]),
        ("ledger.settle", [100, 25]),
        ("checkout.pay", [100, 25]),
        ("checkout.record", [100, 25]),
        ("checkout.issue", [100, 25]),
        ("checkout.attempt", [15, 25]),
        ("checkout.remaining", [paid]),
        ("checkout.authorize", [paid]),
        ("checkout.successful_receipt", [variant("Ok", issued)]),
        ("concurrency.add_receipt", []),
        ("concurrency.racy_receipts", []),
        ("concurrency.safe_receipts", []),
        ("replication.replication_recovers", []),
    ]
    plan = work / "verified.json"
    run(native, "emit-core", project, plan)
    functions = json.loads(plan.read_bytes())["functions"]
    public = {function["label"] for function in functions.values() if function and function["label"]}
    assert {name for name, _ in cases} == public
    seed = 31
    replay = work / "replay.json"
    for name, args in cases:
        options = {}
        flags = []
        if name == "replication.replication_recovers":
            faults = {"delay": [[1, 2]], "partition": [[1, 2, 3, 5]], "crash": [[2, 7, 9]]}
            options["faults"] = faults
            flags = ["--faults", json.dumps(faults)]
        trace = run(native, "run", project, name, "--args", json.dumps(args), "--seed", seed, *flags)
        data = request(name, args, seed=seed, trace=True, **options)
        replay.write_bytes(trace)
        for program in programs:
            assert run(program, data=data) == trace
            if name in ("adapter.count_flags", "concurrency.racy_receipts", "replication.replication_recovers"):
                assert run(program, "--replay", replay, data=data) == trace
    for program in programs:
        run(program, data=request("ledger.debit", [-1, 0]), error="E_PRECONDITION")
        run(program, data=request("ledger.debit", [100]), error="E_INPUT")
        run(program, data=request("missing", []), error="unknown or unsupported entry missing")
        assert run(program, data=request("ledger.debit", [100, 25])) == b"75\n"

    native_state, compiled_state = work / "native.json", work / "compiled.json"
    name = "concurrency.add_receipt"
    for _ in range(2):
        expected = run(native, "run", project, name, "--storage", native_state)
        assert run(programs[0], "--storage", compiled_state, data=request(name, [], trace=True)) == expected
    assert native_state.read_bytes() == compiled_state.read_bytes()

    # Identical source functions can share compiled code while remaining
    # independently addressable by their public names.
    source = work / "aliases.amber"
    source.write_text("""module aliases layer app;
fn first(value: Int) -> Int effects {} requires true; { return value; }
fn second(value: Int) -> Int effects {} requires true; { return value; }
""", encoding="utf-8")
    product = work / "aliases"
    run(native, "build", source, "--aot", "-o", product)
    for name in ("first", "second"):
        assert json.loads(run([product], data=request(name, [2**100]))) == 2**100

print("All billing entry points shared standalone AOT artifacts on native, Preview 3 and browser")
