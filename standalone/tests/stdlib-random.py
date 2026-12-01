import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
target, suffix = ("x86_64-windows", ".exe") if sys.platform == "win32" else ("x86_64-linux", ".elf")
environment = {**os.environ, "PATH": ""}
modulus = 2**32
factor = 1664525
increment = 1013904223


def invoke(host, *args, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=120)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:1600])
    return json.loads(run.stdout) if run.stdout else None


def call(host, name, *args, seed=1, trace=False, error=None):
    request = json.dumps({"function": name, "args": args, "seed": seed, "trace": trace}).encode()
    return invoke(host, request=request, error=error)


def tag(name, *args):
    return {"tag": name, "values": list(args)}


def next_state(current):
    return (factor * current + increment) % modulus


def advance_reference(current, steps):
    # Integer geometric sum, computed modulo the denominator times the word size.
    denominator = factor - 1
    scaled_modulus = denominator * modulus
    total = (pow(factor, steps, scaled_modulus) - 1) % scaled_modulus // denominator
    return (pow(factor, steps, modulus) * current + increment * total) % modulus


def sample_reference(current, bound, attempts):
    cutoff = modulus - modulus % bound
    for _ in range(attempts):
        current = next_state(current)
        if current < cutoff:
            return tag("Draw", current % bound, current)
    return tag("Exhausted", current)


source = """module probe layer app;

fn runtime() -> Vector<Int, 4> effects { Random } {
  let first = sim.roll();
  let second = sim.roll();
  let third = sim.roll();
  let fourth = sim.roll();
  return Vector::<Int, 4>.Items(first, second, third, fourth);
}

fn empty_entropy() -> Option<String> effects { Entropy } {
  return random.bytes(0);
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-random-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["random"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": ["Random", "Entropy"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "random.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    assert invoke(native, "lint", project, "--cache", cache, "--json")["ok"]
    ir = work / "random.ir"
    invoke(native, "emit-core", project, ir, "--cache", cache)
    exe = work / f"random{suffix}"
    preview3 = work / "random.component.wasm"
    browser = work / "random.wasm"
    for compiler, kind, output in (
        (native, target, exe), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    hosts = (
        [*native, "run-ir", ir.as_posix()], [str(exe.resolve())], [wasmtime, "run", "--dir", ".", str(preview3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )
    extreme_seed = ((modulus - 1 - increment) * pow(factor, -1, modulus)) % modulus
    assert next_state(extreme_seed) == modulus - 1
    assert sample_reference(extreme_seed, modulus - 1, 1) == tag("Exhausted", modulus - 1)
    assert sample_reference(extreme_seed, modulus - 1, 2)["tag"] == "Draw"
    for host in hosts:
        for value in (0, 12, -1, modulus, modulus + 1, -10**90, 10**90):
            assert call(host, "random.seed", value) == value % modulus
        for initial in (0, 1, 17, modulus - 1):
            current = initial
            expected = []
            for _ in range(4):
                expected_state = next_state(current)
                assert call(host, "random.next", current) == expected_state
                result = call(host, "random.roll", current)
                assert result == tag("Both", expected_state % 100, expected_state)
                value, current = result["values"]
                expected.append(value)
            observed = call(host, "probe.runtime", seed=initial, trace=True)
            assert observed["result"] == tag("Items", *expected)
            assert observed["trace"] == [{"call": "sim.roll", "value": item} for item in expected]
            assert call(host, "random.advance", initial, 4) == current
        for count in (0, 1, 2, 31, 1001, modulus, 2**200 + 172139):
            assert call(host, "random.advance", 17, count) == advance_reference(17, count)
        for initial, bound, attempts in (
            (1, 6, 0), (17, 1, 1), (1, 100, 3), (extreme_seed, modulus, 1),
            (extreme_seed, modulus - 1, 1), (extreme_seed, modulus - 1, 2), (123456, modulus // 2 + 1, 9),
        ):
            assert call(host, "random.sample_below", initial, bound, attempts) == sample_reference(initial, bound, attempts)
        assert call(host, "probe.empty_entropy") == tag("Some", "")
        call(host, "random.next", modulus, error=b"E_PRECONDITION")
        call(host, "random.advance", 1, -1, error=b"E_PRECONDITION")
        call(host, "random.sample_below", 1, 0, 1, error=b"E_PRECONDITION")
        call(host, "random.sample_below", 1, modulus + 1, 1, error=b"E_PRECONDITION")

    recorded = call(hosts[1], "probe.runtime", seed=17, trace=True)
    recording = work / "random-recording.json"
    recording.write_text(json.dumps(recorded), encoding="utf-8")
    request = b'{"function":"probe.runtime","args":[],"seed":17,"trace":true}'
    for host in hosts:
        assert invoke(host, "--replay", recording, request=request) == recorded
    recorded["trace"][0]["value"] = (recorded["trace"][0]["value"] + 1) % 100
    recording.write_text(json.dumps(recorded), encoding="utf-8")
    for host in hosts:
        invoke(host, "--replay", recording, request=request, error=b"E_REPLAY_MISMATCH")

    print(f"verified {obligations} obligations, simulator sequences, jumps and bounded sampling")
