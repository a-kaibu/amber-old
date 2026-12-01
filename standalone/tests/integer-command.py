import json
import os
import pathlib
import shutil
import struct
import subprocess
import sys
import tempfile
import time


amber = sys.argv[1]
native = [amber]
if sys.argv[2] == "--native-only":
    target = sys.argv[3]
    wasi = None
else:
    wasmtime, component = sys.argv[2:4]
    target = "x86_64-linux"
    wasi = [wasmtime, "run", "--dir", ".", component]


def invoke(host, *arguments, request=None, success=True):
    result = subprocess.run(
        [*host, *map(str, arguments)],
        input=request, capture_output=True, timeout=60,
        env={**os.environ, "PATH": ""},
    )
    assert (result.returncode == 0) == success, (host, arguments, result)
    return result


def input_for(number, function="main", **extra):
    return json.dumps(dict(function=function, args=[number], **extra)).encode()

def for_arguments(*arguments):
    return json.dumps(dict(function="main", args=arguments)).encode()


def assert_freestanding(executable):
    data = executable.read_bytes()
    assert data[:6] == b"\x7fELF\x02\x01" and len(data) < 65536
    machine = struct.unpack_from("<H", data, 18)[0]
    assert machine == {"x86_64-linux": 62, "aarch64-linux": 183}[target]
    start = struct.unpack_from("<Q", data, 32)[0]
    width, count = struct.unpack_from("<HH", data, 54)
    segments = [struct.unpack_from("<I", data, start + index * width)[0] for index in range(count)]
    assert segments == [1, 0x6474E551], segments
    assert b"amber-application-v1" not in data


with tempfile.TemporaryDirectory(prefix="integer-command-", dir="build") as directory:
    work = pathlib.Path(directory)
    if work.is_absolute():
        work = work.relative_to(pathlib.Path.cwd())
    source = work / "command.amber"
    source.write_text("""module command layer app;
type Sample = Int where self >= -200 && self <= 200;
private fn increase(value: Int) -> Int effects {} { return value + 1; }
fn main(value: Sample) -> Int effects {}
    requires value >= -100;
    ensures result == (value + 1) * 2;
{ return increase(value) * 2; }
""")
    cache = work / "cache"
    machine = work / "machine"
    cross = work / "cross"
    options = ("--target", target, "--artifact-cache", cache)
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    if wasi:
        invoke(wasi, "build", source, "--aot", "--target", target, "-o", cross)
        assert cross.read_bytes() == machine.read_bytes()
    assert_freestanding(machine)

    normal = work / "normal"
    invoke(native, "build", source, *options, "-o", normal)
    assert b"amber-application-v1" not in normal.read_bytes()
    fallback = work / "fallback"
    invoke(native, "build", source, *options, "--runtime-template", amber, "-o", fallback)
    assert b"amber-application-v1" in fallback.read_bytes()
    for number in [-100, -99, -1, 0, 1, 199, 200]:
        request = input_for(number)
        oracle = invoke([fallback], request=request).stdout
        assert invoke([machine], request=request).stdout == oracle == f"{(number + 1) * 2}\n".encode()
        assert invoke([normal], request=request).stdout == oracle
    reversed_keys = b'{"a\\u0072gs":[-4],"function":"m\\u0061in"}' + b" " * 30000
    assert invoke([machine], request=reversed_keys).stdout == b"-6\n"
    assert json.loads(invoke([fallback], request=input_for(4, trace=True)).stdout)["result"] == 10
    for seed in [None, 0, 12, 4294967295]:
        request = input_for(4, seed=seed, trace=True)
        assert invoke([machine], request=request).stdout == invoke([fallback], request=request).stdout

    for number in [-101, -201, 201, 9223372036854775807]:
        denied = invoke([machine], request=input_for(number), success=False)
        assert b"E_PRECONDITION" in denied.stderr, denied.stderr
        assert not denied.stdout
    invalid = [
        b"", b"[]", b'{"args":[0]}', b'{"args":[1,2],"function":"main"}',
        b'{"args":[1.0],"function":"main"}', b'{"args":[1e0],"function":"main"}',
        b'{"args":[01],"function":"main"}', b'{"args":[- 1],"function":"main"}',
        b'{"function":"other","args":[1]}', b'{"function":"main","args":[1],"args":[2]}',
        b'{"function":"main","args":[1],}', b'{"function":"main","args":[1]}[]',
        b'{"function":"main","args":[9223372036854775808]}',
        b'{"function":"main","args":[-9223372036854775809]}',
        b'{"function":"main","args":[1],"seed":4294967296}',
        b'{"function":"main","args":[1],"trace":null}',
    ]
    for request in invalid:
        result = invoke([machine], request=request, success=False)
        assert b"E_INPUT" in result.stderr and not result.stdout, (request, result)

    source.write_text("""module scalar layer app;
type Amount = Int where 0 <= self && self <= 100;
fn main(debit: Bool, amount: Amount, exact: Bool) -> Int effects {}
  requires if (debit) { amount <= 30 } else { amount <= 60 };
  requires exact == (amount == 30);
{
  return if (debit) { -amount } else { amount };
}
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    assert_freestanding(machine)
    if wasi:
        invoke(wasi, "build", source, "--aot", "--target", target, "-o", cross)
        assert cross.read_bytes() == machine.read_bytes()
    invoke(native, "build", source, *options, "-o", normal)
    assert b"amber-application-v1" not in normal.read_bytes()
    invoke(native, "build", source, *options, "--runtime-template", amber, "-o", fallback)
    for arguments, amount in [
        ((True, 29, False), -29), ((True, 30, True), -30),
        ((False, 30, True), 30), ((False, 60, False), 60),
    ]:
        request = for_arguments(*arguments)
        expected = f"{amount}\n".encode()
        assert invoke([machine], request=request).stdout == expected
        assert invoke([normal], request=request).stdout == expected
        assert invoke([fallback], request=request).stdout == expected
    for arguments in [(True, 31, False), (False, 61, False), (False, 30, False)]:
        denied = invoke([machine], request=for_arguments(*arguments), success=False)
        assert b"E_PRECONDITION" in denied.stderr and not denied.stdout
    for arguments in [(1, 30, True), (True, True, True), (True, 30, 0), (True, 30, "true")]:
        invalid_type = invoke([machine], request=for_arguments(*arguments), success=False)
        assert b"E_INPUT" in invalid_type.stderr and not invalid_type.stdout
    request = b'{"function":"main","args":[true,30,true],"trace":true}'
    record = work / "scalar-record.json"
    recorded = invoke([fallback], request=request).stdout
    record.write_bytes(recorded)
    assert invoke([machine], "--replay", record, request=request).stdout == recorded

    source.write_text("""module toggle layer app;
fn main(enabled: Bool) -> Bool effects {}
  requires enabled;
{
  return !enabled;
}
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    assert_freestanding(machine)
    assert invoke([machine], request=for_arguments(True)).stdout == b"false\n"
    denied = invoke([machine], request=for_arguments(False), success=False)
    assert b"E_PRECONDITION" in denied.stderr and not denied.stdout


    source.write_text("""module pass_through layer app;
fn main(positive: Bool, amount: Int) -> Int effects {}
  requires true;
{
  return if (positive) { amount } else { -amount };
}
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    assert invoke([machine], request=for_arguments(False, 2**180)).stdout == f"{-(2**180)}\n".encode()

    source.write_text("""module network_scalar layer app;
type Amount = Int where 0 <= self && self <= 100;
fn main(enabled: Bool, amount: Amount) -> Bool effects {Network} {
  return enabled && sim.send(1, 2, amount);
}
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    assert invoke([machine], request=for_arguments(True, 7)).stdout == b"true\n"
    assert invoke([machine], request=for_arguments(False, 7)).stdout == b"false\n"

    source.write_text("""module dispatch layer app;
type Small = Int where 0 <= self && self <= 100;
enum Summary { Paid(Int, Bool), Pending }
fn charge(enabled: Bool, amount: Small) -> Summary effects {}
  requires enabled && amount >= 10;
{
  return Summary.Paid(amount, enabled);
}
fn tick() -> Int effects {Clock} { return sim.now(); }
fn larger(value: Small) -> Int effects {}
  requires value >= 20;
{ return value; }
fn smaller(value: Small) -> Int effects {}
  requires value <= 10;
{ return value; }
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    assert_freestanding(machine)
    if wasi:
        invoke(wasi, "build", source, "--aot", "--target", target, "-o", cross)
        assert cross.read_bytes() == machine.read_bytes()
    invoke(native, "build", source, *options, "-o", normal)
    for request, expected in [
        (br'{"args":[true,12],"function":"ch\u0061rge"}', {"tag": "Paid", "values": [12, True]}),
        (b'{"function":"tick"}', 1700000000),
        (b'{"function":"tick","args":null}', 1700000000),
        (b'{"function":"larger","args":[20]}', 20),
        (b'{"function":"smaller","args":[10]}', 10),
    ]:
        observed = invoke([machine], request=request).stdout
        assert observed == invoke([normal], request=request).stdout
        assert json.loads(observed) == expected
    for request in [
        b'{"function":"charge","args":[false,12]}',
        b'{"function":"larger","args":[10]}',
        b'{"function":"smaller","args":[20]}',
    ]:
        denied = invoke([machine], request=request, success=False)
        assert b"E_PRECONDITION" in denied.stderr and not denied.stdout
    for request in [
        b'{"function":"charge","args":[1,12]}',
        b'{"args":[true,12],"function":"tick"}',
        b'{"function":"charge","args":[true]}',
        b'{"function":"charge","args":[true,12,12]}',
        b'{"function":"absent","args":[]}',
    ]:
        denied = invoke([machine], request=request, success=False)
        assert b"E_INPUT" in denied.stderr and not denied.stdout
    request = b'{"function":"tick","trace":true,"seed":17}'
    record.write_bytes(invoke([normal], request=request).stdout)
    assert invoke([machine], "--replay", record, request=request).stdout == record.read_bytes()
    source.write_text(source.read_text() + "fn uncapped(value: Int) -> Int effects {} { return value; }\n")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    request = json.dumps(dict(function="uncapped", args=[2**200])).encode()
    assert invoke([machine], request=request).stdout == f"{2**200}\n".encode()

    project = work / "identity"
    project.mkdir()
    (project / "policy.json").write_text('{"layers":{"app":{"depends_on":[],"effects":[]}}}')
    full = project / "main.amber"
    definition = """module wide layer app;
fn main(input: Int) -> Int effects {}
    requires input >= -9223372036854775808 && input <= 9223372036854775807;
{ return input; }
"""
    full.write_text(definition)
    invoke(native, "build", project, "--aot", "-o", machine)
    for number in [-9223372036854775808, -1, 0, 9223372036854775807]:
        request = input_for(number, "wide.main")
        assert invoke([machine], request=request).stdout == f"{number}\n".encode()
    for incompatible in [
        definition.replace("return input;", "return input + 1;"),
        definition.replace("input >= -9223372036854775808 && input <= 9223372036854775807", "true"),
    ]:
        full.write_text(incompatible)
        result = invoke(native, "build", project, "--aot", "-o", work / "invalid", success=False)
        assert b"E_AOT_" in result.stderr and not (work / "invalid").exists(), result
    full.write_text(definition.replace(
        "input >= -9223372036854775808 && input <= 9223372036854775807",
        "input == 1 || input == 3",
    ))
    invoke(native, "build", project, "--aot", "-o", machine)
    for number in [1, 3]:
        assert invoke([machine], request=input_for(number, "wide.main")).stdout == f"{number}\n".encode()
    denied = invoke([machine], request=input_for(2, "wide.main"), success=False)
    assert b"E_PRECONDITION" in denied.stderr

    source.write_text("""module withdrawal layer app;
type Balance = Int where self >= 0 && self <= 1000;
fn main(balance: Balance, amount: Int, fee: Int) -> Int effects {}
    requires amount >= 0 && fee >= 0;
    requires amount + fee <= balance;
    requires fee != 1 || amount != 0;
{ return balance - amount - fee; }
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    if wasi:
        invoke(wasi, "build", source, "--aot", "--target", target, "-o", cross)
        assert machine.read_bytes() == cross.read_bytes()
    invoke(native, "build", source, *options, "-o", fallback)
    for arguments in [(100, 25, 1), (1000, 1000, 0), (1000, 0, 1000), (0, 0, 0), (1, 1, 0)]:
        request = for_arguments(*arguments)
        assert invoke([machine], request=request).stdout == invoke([fallback], request=request).stdout
    for arguments in [(100, 100, 1), (1001, 0, 0), (10, -1, 1), (10, 0, 1), (1, 0, -1)]:
        request = for_arguments(*arguments)
        assert b"E_PRECONDITION" in invoke([machine], request=request, success=False).stderr
        invoke([fallback], request=request, success=False)
    for arguments in [(9, 1), (9, 1, 2, 3)]:
        assert b"E_INPUT" in invoke([machine], request=for_arguments(*arguments), success=False).stderr

    source.write_text("""module wide layer app;
type Signed = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
fn main(left: Signed, right: Signed) -> Int effects {}
    requires left - right <= 9223372036854775807;
{ return left; }
""")
    invoke(native, "build", source, "--aot", "-o", machine)
    low, high = -(1 << 63), (1 << 63) - 1
    for left, right in [(low, high), (high, 0), (low, low), (high, -1), (high, low)]:
        admissible = left - right <= high
        result = invoke([machine], request=for_arguments(left, right), success=admissible)
        if admissible:
            assert result.stdout == f"{left}\n".encode()
        else:
            assert b"E_PRECONDITION" in result.stderr

    source.write_text("""module quotient layer app;
type Signed = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
fn main(value: Signed, divisor: Int) -> Int effects {}
    requires divisor == -3 || divisor == 3;
{ return value / divisor; }
""")
    invoke(native, "build", source, "--aot", "-o", machine)
    for value in [low, -10, 0, 10, high]:
        for divisor in [-3, 3]:
            expected = (value // 3) * (1 if divisor > 0 else -1)
            assert invoke([machine], request=for_arguments(value, divisor)).stdout == f"{expected}\n".encode()
    assert b"E_PRECONDITION" in invoke([machine], request=for_arguments(1, 0), success=False).stderr

    source.write_text("""module underflow layer app;
type Signed = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
fn main(value: Signed) -> Int effects {} {
    return if value >= 0 { 0 } else { value - 1 };
}
""")
    denied = invoke(native, "build", source, "--aot", *options, "-o", work / "underflow", success=False)
    assert b"E_AOT_RANGE" in denied.stderr and not (work / "underflow").exists()

    names = [f"value{index}" for index in range(17)]
    parameters = ", ".join(f"{name}: Bit" for name in names)
    values = " + ".join(f"{name} * {index + 1}" for index, name in enumerate(names))
    source.write_text(f"""module wideargs layer app;
type Bit = Int where self >= 0 && self <= 1;
fn main({parameters}) -> Int effects {{}} {{ return {values}; }}
""")
    invoke(native, "build", source, "--aot", "-o", machine)
    bits = [int(index % 3 == 1) for index in range(len(names))]
    expected = sum(index * bit for index, bit in enumerate(bits, 1))
    assert invoke([machine], request=for_arguments(*bits)).stdout == f"{expected}\n".encode()

    billing = work / "billing"
    shutil.copytree("examples/billing", billing)
    (billing / "command.amber").write_text("""module command layer application;
fn attempt(balance: ledger.Balance, amount: ledger.Amount) -> checkout.Payment effects {Clock, Random}
    requires balance <= 9223372036854775807 && amount <= 9223372036854775807;
{ return checkout.attempt(balance, amount); }

fn accept(balance: ledger.Balance, amount: ledger.Amount) -> Bool effects {}
    requires balance <= 9223372036854775807 && amount <= 9223372036854775807;
{ return balance >= amount; }
""")
    entry = ("--entry", "command.attempt")
    invoke(native, "build", billing, "--aot", *entry, *options, "-o", machine)
    if wasi:
        invoke(wasi, "build", billing, "--aot", *entry, "--target", target, "-o", cross)
        assert machine.read_bytes() == cross.read_bytes()
    assert_freestanding(machine)
    invoke(native, "build", billing, *options, "-o", fallback)
    for args, seed in [([100, 25], 1), ([100, 25], 0), ([10, 11], 9),
                       ([30, 30], 4294967295), ([high, 1], 16)]:
        for trace in [False, True]:
            request = json.dumps(dict(function="command.attempt", args=args, seed=seed, trace=trace)).encode()
            expected = invoke([fallback], request=request).stdout
            assert invoke([machine], request=request).stdout == expected
            if trace:
                value = json.loads(expected)
                if args[0] >= args[1]:
                    assert [event["call"] for event in value["trace"]] == ["sim.now", "sim.roll"]
                    assert value["result"]["values"][0]["values"][0] == args[0] - args[1]
                else:
                    assert value["trace"] == []
                    assert value["result"] == {"tag": "Declined", "values": [args[0]]}
    request = b'{"function":"command.attempt","args":[100,0],"trace":true}'
    denied = invoke([machine], request=request, success=False)
    assert b"E_PRECONDITION" in denied.stderr and not denied.stdout
    request = b'{"function":"command.attempt","args":[100,25],"seed":7,"trace":true}'
    start = max(1700000000, int(time.time()))
    live = invoke([machine], "--wall-clock", "--system-random", request=request).stdout
    end = max(1700000000, int(time.time()))
    recorded = json.loads(live)
    assert recorded["clock"] == "wall" and recorded["random"] == "system"
    reading, draw = recorded["trace"]
    assert reading["call"] == "sim.now" and start <= reading["value"] <= end
    assert draw["call"] == "sim.roll" and 0 <= draw["value"] < 100
    assert recorded["result"]["values"][0]["values"] == [75, reading["value"], draw["value"]]
    recording = work / "recording.json"
    recording.write_bytes(live)
    assert invoke([fallback], "--replay", recording, request=request).stdout == live
    assert invoke([machine], "--replay", recording, request=request).stdout == live
    reference = invoke([fallback], "--wall-clock", "--system-random", request=request).stdout
    recording.write_bytes(reference)
    inherited_seed = b'{"function":"command.attempt","args":[100,25],"trace":true}'
    assert invoke([machine], "--replay", recording, request=inherited_seed).stdout == reference
    if wasi:
        # The WASI filesystem interface leaves executable permission to the host.
        cross.chmod(0o755)
        assert invoke([cross], "--replay", recording, request=inherited_seed).stdout == reference
    without_trace = b'{"function":"command.attempt","args":[100,25]}'
    result_only = invoke([machine], "--replay", recording, request=without_trace).stdout
    assert json.loads(result_only) == json.loads(reference)["result"]
    altered_seed = b'{"function":"command.attempt","args":[100,25],"seed":8,"trace":true}'
    assert b"E_REPLAY_MISMATCH" in invoke(
        [machine], "--replay", recording, request=altered_seed, success=False,
    ).stderr

    def reordered(value):
        if isinstance(value, dict):
            return {k: reordered(v) for k, v in reversed(list(value.items()))}
        if isinstance(value, list):
            return [reordered(v) for v in value]
        return value

    alternate_encoding = json.dumps(reordered(json.loads(reference)), indent=2)
    recording.write_text(alternate_encoding.replace('"Paid"', '"Pa\\u0069d"'))
    assert invoke([machine], "--replay", recording, request=inherited_seed).stdout == reference
    events = json.loads(reference)["trace"]
    for path, replacement, error in [
        (("result", "values", 0, "values", 0), 74, b"E_REPLAY_MISMATCH"),
        (("trace", 0, "value"), 1, b"E_REPLAY_CLOCK"),
        (("trace", 1, "value"), 100, b"E_REPLAY_RANDOM"),
        (("trace",), events[::-1], b"E_REPLAY_CLOCK"),
        (("trace",), [*events, events[0]], b"E_REPLAY_MISMATCH"),
        (("trace",), events[:-1], b"E_REPLAY_MISMATCH"),
        (("result", "values", 0, "tag"), "Declined", b"E_REPLAY_MISMATCH"),
        (("unsupported",), 1, b"E_REPLAY"),
    ]:
        tampered = json.loads(reference)
        owner = tampered
        for field in path[:-1]:
            owner = owner[field]
        owner[path[-1]] = replacement
        recording.write_text(json.dumps(tampered))
        refused = invoke([machine], "--replay", recording, request=inherited_seed, success=False)
        assert error in refused.stderr and not refused.stdout, refused
    simulated = invoke([fallback], request=request).stdout
    recording.write_bytes(simulated)
    assert invoke([machine], "--replay", recording, "--wall-clock", "--system-random",
                  request=inherited_seed).stdout == simulated
    invoke(native, "build", billing, "--aot", "--entry", "command.accept", *options, "-o", cross)
    assert invoke([cross], request=b'{"function":"command.accept","args":[100,25]}').stdout == b"true\n"
    invoke(native, "build", billing, "--aot", *entry, *options, "-o", cross)
    assert machine.read_bytes() == cross.read_bytes()
    denied = invoke(native, "build", billing, "--aot", "--entry", "command.missing", *options, "-o", cross, success=False)
    assert b"no public function command.missing" in denied.stderr

    source.write_text("""module aggregate layer app;
enum Flag { Enabled(Bool), Disabled }
fn main() -> Vector<Flag, 2> effects {} {
    return Vector::<Flag, 2>.Items(Flag.Disabled, Flag.Enabled(true));
}
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    invoke(native, "build", source, *options, "-o", fallback)
    request = b'{"function":"main","args":[]}'
    assert invoke([machine], request=request).stdout == invoke([fallback], request=request).stdout
    request = b'{"function":"main","args":[],"trace":true}'
    vector = invoke([fallback], request=request).stdout
    recording.write_bytes(vector)
    assert invoke([machine], "--replay", recording, request=request).stdout == vector
    wrong_vector = json.loads(vector)
    wrong_vector["result"]["values"][1]["values"] = [False]
    recording.write_text(json.dumps(wrong_vector))
    refused = invoke([machine], "--replay", recording, request=request, success=False)
    assert b"E_REPLAY_MISMATCH" in refused.stderr and not refused.stdout
    source.write_text("""module emptyvec layer app;
fn main() -> Vector<Int, 0> effects {} { return Vector::<Int, 0>.Items(); }
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    request = b'{"function":"main","args":[]}'
    assert invoke([machine], request=request).stdout == b'"Items"\n'

    effects = "\n".join(f"let seen{index} = sim.now();" for index in range(251))
    source.write_text(f"""module many layer app;
fn main() -> Int effects {{Clock, Random}} {{
{effects}
    return sim.roll();
}}
""")
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    invoke(native, "build", source, *options, "-o", fallback)
    request = b'{"function":"main","args":[],"trace":true}'
    expected = invoke([fallback], request=request).stdout
    assert len(json.loads(expected)["trace"]) == 252
    assert invoke([machine], request=request).stdout == expected
    recording.write_bytes(expected)
    assert invoke([machine], "--replay", recording, request=request).stdout == expected

print("Amber linked and executed verified JSON commands without embedded IR")
