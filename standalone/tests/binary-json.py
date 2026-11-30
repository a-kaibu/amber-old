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
source = Path("standalone/tests/binary-json.amber")


def invoke(host, *args, data=None, fails=False):
    result = subprocess.run(
        [*host, *map(str, args)], input=data, env=environment, capture_output=True, timeout=90,
    )
    assert (result.returncode != 0) == fails, (result.args, result.stdout, result.stderr)
    return result


def tagged(tag, *values):
    return {"tag": tag, "values": list(values)}


def request(function, arguments, **options):
    return json.dumps({"function": function, "args": arguments, **options}).encode()


with tempfile.TemporaryDirectory(prefix="binary-json-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())

    proof = work / "binary-proof.json"
    invoke(native, "certify", source, proof)
    invoke(wasi, "audit", source, proof)
    binary = work / "binary"
    component = work / "binary.wasm"
    invoke(native, "build", source, "--aot", "-o", binary)
    invoke(wasi, "build", source, "--aot", "-o", component)

    bytes_object = {"bytes": "80ff00"}
    all_bytes = {"bytes": bytes(range(256)).hex()}
    packet = tagged("Packet", tagged("Both", bytes_object, tagged(
        "Items", tagged("Some", all_bytes), "None",
    )))
    cases = [
        ("identity", ["雪😀\x00"], "雪😀\x00"),
        ("identity", [r"\xFF"], r"\xFF"),
        ("identity", [{"bytes": "80FF00"}], bytes_object),
        ("identity", [{"bytes": "e99baa"}], "雪"),
        ("identity", [{"bytes": ""}], ""),
        ("identity", [all_bytes], all_bytes),
        ("fragment", ["雪😀", 1], {"bytes": "e9"}),
        ("fragment", ["雪😀", 3], "雪"),
        ("packet", [bytes_object, all_bytes], packet),
        ("forward", [packet], packet),
        ("restricted", [bytes_object], 0),
        ("several_results", [], {"bytes": "ff"}),
        ("one_byte_equal", [{"bytes": "80"}, {"bytes": "80"}], True),
        ("one_byte_equal", [{"bytes": "80"}, {"bytes": "81"}], False),
    ]
    commands = ([str(binary)], [wasmtime, "run", "--dir", ".", str(component)])
    for function, args, expected in cases:
        for host in (native, wasi):
            response = invoke(host, "run", source, function, "--args", json.dumps(args))
            assert json.loads(response.stdout)["result"] == expected
        for host in commands:
            assert json.loads(invoke(host, data=request(function, args)).stdout) == expected

    for args in [[{"bytes": "f"}], [{"bytes": "g0"}], [{"bytes": 0}], [{"bytes": "ff", "extra": 0}]]:
        for host in commands:
            failed = invoke(host, data=request("identity", args), fails=True)
            assert b"E_INPUT" in failed.stderr

    recording = work / "recording.json"
    observation = invoke(commands[0], data=request("forward", [packet], trace=True)).stdout
    assert json.loads(observation)["result"] == packet
    recording.write_bytes(observation)
    replayed = invoke(commands[1], "--replay", recording, data=request("forward", [packet], trace=True))
    assert json.loads(replayed.stdout) == json.loads(observation)

    invalid = work / "invalid.amber"
    invalid.write_text(r"""module bad layer app;
fn invalid(value: String) -> Bool effects {}
    requires value == "\x80\xff\x00";
    ensures result;
{
    return false;
}
""", encoding="utf-8")
    for host in (native, wasi):
        failed = invoke(host, "check", invalid, "--json", fails=True)
        diagnostic = json.loads(failed.stdout)["diagnostics"][0]
        assert diagnostic["counterexample"] == {"a_value": bytes_object}, diagnostic
        analysis = json.loads(invoke(host, "spec-check", source, "restricted").stdout)
        example = analysis["functions"]["restricted"]["example"]
        assert example["arguments"] == {"value": bytes_object}, example
        analysis = json.loads(invoke(host, "spec-check", source, "several_results").stdout)
        results = analysis["functions"]["several_results"]["example"]["results"]
        assert results[0] != results[1]
        for value in results:
            assert len(value["bytes"]) == 2 and int(value["bytes"], 16) >= 128, value

    fuzz = work / "binary.amber"
    fuzz.write_bytes(source.read_bytes())
    tests = work / "binary_test.amber"
    tests.write_text(r"""
fuzz bytewise_replay(value: String) effects {}
    requires value == "\x80\xff\x00";
{
    cases 1;
    assert text.length(value) == 4;
}
""", encoding="utf-8")
    failure = work / "test-failure.json"
    recorded = invoke(native, "test", fuzz, "--record", failure, fails=True)
    assert json.loads(failure.read_bytes())["arguments"] == [bytes_object]
    repeated = invoke(wasi, "test", fuzz, "--replay", failure, fails=True)
    assert json.loads(recorded.stdout) == json.loads(repeated.stdout)

    old_record = failure.read_bytes()
    fixed_test = tests.read_text(encoding="utf-8").replace("text.length(value) == 4", "text.length(value) == 3")
    tests.write_text(fixed_test, encoding="utf-8")
    for host in (native, wasi):
        replay = invoke(host, "test", fuzz, "--replay", failure)
        report = json.loads(replay.stdout)
        assert report["ok"] and report["results"][0]["arguments"] == [bytes_object], report
    assert failure.read_bytes() == old_record

print("Binary Strings round-trip through proofs, diagnostics, tests and native / Preview 3 AOT")
