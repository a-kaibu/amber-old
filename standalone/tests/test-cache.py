import json
import os
import subprocess
import sys
from pathlib import Path


amber, wasmtime, component = sys.argv[1:]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
work = Path("build/test-cache")
work.mkdir(parents=True, exist_ok=True)
cache = work / "entries"
# Isolate repetitions of this test without relying on filesystem timestamp granularity.
for entry in cache.glob("*.test"):
    entry.unlink()
source = work / "example.amber"
tests = work / "example_test.amber"
definition = """module example layer domain;
fn current() -> Int effects {} { return calculate(); }
fn calculate() -> Int effects {} { return 11; }
"""
source.write_text(definition, encoding="utf-8")
tests.write_text(
    """test independent effects {} { assert true; }
test uses_value effects {} { assert current() == 11; }
fuzz numeric_text(value: String) effects {} requires value == "123"; {
    cases 1;
    assert value != "123";
}
""",
    encoding="utf-8",
)
env = dict(os.environ, PATH="")


def test(host, *options, passes=True):
    result = subprocess.run(
        [*host, "test", source, "--cache", cache, *options],
        env=env,
        capture_output=True,
        timeout=30,
    )
    assert (result.returncode == 0) == passes, result.stderr
    return result.stdout


passed = test(native, "--kind", "test")
original = set(cache.glob("*.test"))
assert len(original) == 2
for entry in original:
    os.utime(entry, (1, 1))
assert test(wasi, "--kind", "test") == passed
assert set(cache.glob("*.test")) == original
assert all(entry.stat().st_mtime == 1 for entry in original)

source.write_text(definition.replace("return 11", "return 12"), encoding="utf-8")
result = json.loads(test(native, "--kind", "test", passes=False))
assert [(row["name"], row["ok"]) for row in result["results"]] == [
    ("independent", True),
    ("uses_value", False),
]
changed, = set(cache.glob("*.test")) - original
changed.write_bytes(b"truncated")
assert result == json.loads(test(wasi, "--kind", "test", passes=False))
assert changed.read_bytes() != b"truncated"

failure = work / "failure.json"
failed = test(native, "--kind", "fuzz", "--record", failure, passes=False)
first = failure.read_bytes()
assert json.loads(first)["arguments"] == ["123"]
failure.unlink()
assert test(wasi, "--kind", "fuzz", "--record", failure, passes=False) == failed
assert failure.read_bytes() == first
replayed = json.loads(test(wasi, "--replay", failure, passes=False))
assert replayed["results"][0]["arguments"] == ["123"]

original_tests = tests.read_text(encoding="utf-8")
tests.write_text(
    original_tests.replace('assert value != "123";', 'assert value == "123";'),
    encoding="utf-8",
)
fixed = test(native, "--replay", failure)
assert test(wasi, "--replay", failure) == fixed
assert json.loads(fixed) == {
    "ok": True,
    "results": [{
        "name": "numeric_text", "kind": "fuzz", "ok": True, "tested": 1,
        "arguments": ["123"], "seed": json.loads(first)["seed"],
    }],
}
assert failure.read_bytes() == first

simulation = """
simulation replay_write effects {Storage} {
    seeds 2;
    faults { write(1); }
    assert sim.save(7, 9);
}
"""
selected = tests.read_text(encoding="utf-8")
tests.write_text(selected + simulation, encoding="utf-8")
case = work / "simulation.json"
test(native, "--kind", "simulation", "--record", case, passes=False)
saved = json.loads(case.read_bytes())
assert saved["arguments"] == [] and saved["faults"] == {"write": [1]}
updated = simulation.replace("    faults { write(1); }\n", "").replace("assert sim.save", "assert !sim.save")
tests.write_text(selected + updated, encoding="utf-8")
fixed = test(wasi, "--replay", case)
assert test(native, "--replay", case) == fixed
assert json.loads(fixed) == {
    "ok": True,
    "results": [{
        "name": "replay_write", "kind": "simulation", "ok": True, "tested": 1,
        "seed": saved["seed"], "faults": saved["faults"],
    }],
}

with tests.open("a", encoding="utf-8") as stream:
    stream.write(
        "test ordering_z effects {} { assert false; }\n"
        "test ordering_a effects {} { assert false; }\n"
    )
report = json.loads(test(native, "--filter", "ordering_", "--kind", "test", "--record", failure, passes=False))
assert [row["name"] for row in report["results"]] == ["ordering_a", "ordering_z"]
assert json.loads(failure.read_bytes())["name"] == "ordering_a"
