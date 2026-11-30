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


def request(name, *args):
    return dict(function=name, args=args, trace=True)


def oracle(source, entry, args, *options):
    return run(native, "run", source, entry, "--args", json.dumps(args), *options)


with tempfile.TemporaryDirectory(prefix="foreign-command-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    record = work / "trace.json"
    billing = Path("examples/billing")
    maximum = 2**64 - 1
    name = "adapter.count_flags"
    commands = build(billing, name, work)
    for value, count in [(0, 0), (1, 1), (2**63, 1), (maximum, 64), (2**63 + 33, 3)]:
        expected = oracle(billing, name, [value])
        trace = json.loads(expected)
        assert trace["result"] == count
        assert trace["trace"] == [{"call": name, "arguments": [value], "value": count}]
        record.write_bytes(expected)
        for command in commands:
            assert run(command, request=request(name, value)) == expected
            assert run(command, "--replay", record, request=request(name, value)) == expected

    original = json.loads(oracle(billing, name, [maximum]))
    for value, error in [(63, None), (0, "E_FOREIGN_POSTCONDITION"),
                         (65, "E_FOREIGN_POSTCONDITION"), (True, "E_FOREIGN_POSTCONDITION"),
                         (1 << 80, "E_FOREIGN_POSTCONDITION"), ("64", "E_FOREIGN_REPLAY")]:
        trace = json.loads(json.dumps(original))
        trace["result"] = value
        trace["trace"][0]["value"] = value
        record.write_text(json.dumps(trace))
        for command in commands:
            output = run(command, "--replay", record, request=request(name, maximum), error=error)
            if not error:
                assert json.loads(output) == trace
    record.write_text(json.dumps(original))
    for command in commands:
        run(command, "--replay", record, request=request(name, 42), error="E_FOREIGN_REPLAY")
        for masked in (-1, maximum + 1):
            run(command, request=request(name, masked), error="E_PRECONDITION")

    name = "adapter.enabled_flags"
    commands = build(billing, name, work)
    for value in (0, maximum):
        expected = oracle(billing, name, [value])
        for command in commands:
            assert run(command, request=request(name, value)) == expected

    bits = Path("standalone/tests/portable_bits.amber")
    for name, value, expected in (
        ("bit_length", maximum, 64),
        ("leading_zeros", 1 << 62, 1),
        ("trailing_zeros", 1 << 63, 63),
    ):
        commands = build(bits, name, work)
        reference = oracle(bits, name, [value])
        assert json.loads(reference)["result"] == expected
        for command in commands:
            assert run(command, request=request(name, value)) == reference

    project = Path("standalone/tests/foreign_provider")
    name = "adapter.adjust"
    commands = build(project, name, work)
    for value in (0, 19, 100):
        expected = oracle(project, name, [value])
        assert json.loads(expected)["result"] == value * 2
        record.write_bytes(expected)
        for command in commands:
            assert run(command, request=request(name, value)) == expected
            assert run(command, "--replay", record, request=request(name, value)) == expected

    source = work / "mixed.amber"
    source.write_text("""module mixed layer app;
type Word = Int where self >= -2147483648 && self <= 2147483647;
type Long = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
type Mask = Int where self >= 0 && self <= 18446744073709551615;
extern go checked "example.invalid/check" Accept fn accept(flag: Bool as bool, value: Word as int, epoch: Long as int64, mask: Mask as uint64) -> Bool as bool effects {Foreign} {
    requires flag || value == 0;
    ensures result == (flag && value < epoch && mask > 0);
}
fn save_then_call() -> Bool effects {Storage, Foreign} {
    let saved = sim.save(1, 2);
    return accept(true, -2147483648, 9223372036854775807, 18446744073709551615);
}
""")
    name = "accept"
    commands = build(source, name, work)
    for arguments, outcome in [([True, -2**31, 2**63 - 1, maximum], True), ([False, 0, 0, 0], False)]:
        valid = dict(result=outcome, seed=1, trace=[dict(call=name, arguments=arguments, value=outcome)])
        record.write_text(json.dumps(valid))
        expected = oracle(source, name, arguments, "--replay", record)
        for command in commands:
            assert run(command, "--replay", record, request=request(name, *arguments)) == expected
            run(command, request=request(name, *arguments), error="E_FOREIGN_LINK")
        valid["trace"][0]["value"] = not outcome
        record.write_text(json.dumps(valid))
        for command in commands:
            run(command, "--replay", record, request=request(name, *arguments), error="E_FOREIGN_POSTCONDITION")

    for command in commands:
        run(command, request=request(name, 1, 0, 0, 0), error="E_INPUT")
        run(command, request=request(name, True, 2**31, 0, 0), error="E_PRECONDITION")
        run(command, request=request(name, False, 1, 0, 0), error="E_PRECONDITION")

    name = "save_then_call"
    commands = build(source, name, work)
    state = work / "storage.json"
    snapshot = b'{"format":"amber-storage-v1","entries":[["1","7"]]}\n'
    for command in commands:
        state.write_bytes(snapshot)
        run(command, "--storage", state, request=request(name), error="E_FOREIGN_LINK")
        assert state.read_bytes() == snapshot

print("Linux and WASI Preview 3 checked and replayed native foreign calls without Go or embedded Amber IR")