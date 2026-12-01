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


def invoke(host, *args, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=120)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:1600])
    return json.loads(run.stdout) if run.stdout else None


def call(host, storage, name, *args, seed=1, trace=False, faults=()):
    request = json.dumps({
        "function": name, "args": args, "seed": seed, "trace": trace, "faults": {"write": faults},
    }).encode()
    return invoke(host, "--storage", storage, request=request)


def tag(name, *values):
    return {"tag": name, "values": list(values)}


source = """module probe layer app;

fn race(key: Int, first: Int, second: Int) -> Pair<atomic.Exchange, atomic.Exchange> effects { Schedule, Storage } {
  return parallel {
    return atomic.compare_exchange(key, 0, first);
  } and {
    return atomic.compare_exchange(key, 0, second);
  };
}

fn additions(key: Int, first: Int, second: Int) -> Pair<atomic.Update, atomic.Update> effects { Schedule, Storage } {
  return parallel {
    return atomic.fetch_add(key, first);
  } and {
    return atomic.fetch_add(key, second);
  };
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-atomic-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["atomic"],
        "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Schedule", "Storage"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "atomic.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    assert invoke(native, "lint", project, "--cache", cache, "--json")["ok"]
    image = work / "atomic.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)
    executable = work / f"atomic{suffix}"
    preview3 = work / "atomic.component.wasm"
    browser = work / "atomic.wasm"
    for compiler, kind, output in (
        (native, target, executable), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    live = ([*native, "run-ir", image.as_posix()], [str(executable.resolve())],
            [wasmtime, "run", "--dir", ".", str(preview3.resolve())])
    browser_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    storage = work / "state.json"
    tape = work / "trace.json"
    key, first, second = 2**94, 2**170, -(2**123 + 1)
    for host in live:
        storage.unlink(missing_ok=True)
        assert call(host, storage, "atomic.load", key) == 0
        assert call(host, storage, "atomic.store", key, first) is True
        assert call(host, storage, "atomic.swap", key, second, faults=(1,)) == tag("WriteFailed", first)
        assert call(host, storage, "atomic.swap", key, second) == tag("Updated", first)
        assert call(host, storage, "atomic.fetch_add", key, first, faults=(1,)) == tag("WriteFailed", second)
        assert call(host, storage, "atomic.fetch_add", key, first) == tag("Updated", second)
        assert call(host, storage, "atomic.load", key) == first + second

    winners = set()
    for seed, faults in ((1, ()), (3, ()), (1, (1,)), (3, (1,))):
        recorded = None
        for host in live:
            storage.unlink(missing_ok=True)
            race = call(host, storage, "probe.race", key, first, second, seed=seed, trace=True, faults=faults)
            assert recorded is None or race == recorded
            recorded = race
            result = race["result"]["values"]
            winner = result.index("Swapped")
            value = (first, second)[winner]
            assert result[1 - winner] == ("WriteFailed" if faults else tag("Different", value))
            if not faults:
                winners.add(winner)
            assert call(host, storage, "atomic.load", key) == value
            adds = call(host, storage, "probe.additions", key, first, second, seed=seed)["values"]
            assert adds in (
                [tag("Updated", value), tag("Updated", value + first)],
                [tag("Updated", value + second), tag("Updated", value)],
            )
            assert call(host, storage, "atomic.load", key) == value + first + second

        tape.write_text(json.dumps(recorded), encoding="utf-8")
        replay = json.dumps({"function": "probe.race", "args": [key, first, second], "trace": True}).encode()
        for host in (*live, browser_host):
            assert invoke(host, "--replay", tape, request=replay) == recorded
        update = next(event for event in recorded["trace"] if event["call"] == "sim.save")
        update["value"] = not update["value"]
        tape.write_text(json.dumps(recorded), encoding="utf-8")
        invoke(browser_host, "--replay", tape, request=replay, error=b"E_REPLAY_MISMATCH")
    assert winners == {0, 1}

    print(f"verified {obligations} obligations, atomic exchanges, additive updates and replay")
