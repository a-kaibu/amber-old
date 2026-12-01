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
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=150)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:450], run.stderr[:1800])
    return json.loads(run.stdout) if run.stdout else None


def request(name, args, seed=1, trace=False, faults=()):
    return json.dumps({
        "function": name, "args": args, "seed": seed, "trace": trace, "faults": {"write": faults},
    }).encode()


def call(host, store, name, *args, **options):
    return invoke(host, "--storage", store, request=request(name, args, **options))


def tag(name, *values):
    return {"tag": name, "values": list(values)}


source = """module probe layer app;

fn observe(handle: task.Handle) -> Pair<task.Update, task.Status> effects { Schedule, Storage } {
  return parallel {
    return task.request_cancel(handle);
  } and {
    return task.status(handle);
  };
}

fn race(handle: task.Handle) -> Pair<task.Update, task.Update> effects { Schedule, Storage } {
  return parallel {
    return task.request_cancel(handle);
  } and {
    return task.finish(handle, task.Outcome.Success);
  };
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-task-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["task"],
        "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Schedule", "Storage"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "task.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    assert invoke(native, "lint", project, "--cache", cache, "--json")["ok"]
    image = work / "task.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)
    executable = work / f"task{suffix}"
    preview3 = work / "task.component.wasm"
    browser = work / "task.wasm"
    for compiler, kind, output in (
        (native, target, executable), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    live = ([*native, "run-ir", image.as_posix()], [str(executable.resolve())],
            [wasmtime, "run", "--dir", ".", str(preview3.resolve())])
    browser_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    store = work / "tasks.json"
    recording = work / "trace.json"
    key = -(2**172)
    first, second = (tag("Ref", key, generation) for generation in (1, 2))
    for host in live:
        store.unlink(missing_ok=True)

        def use(name, *args, **options):
            return call(host, store, f"task.{name}", *args, **options)

        assert use("status", first) == "Stale"
        assert use("request_cancel", first) == tag("Unchanged", "Stale")
        assert use("start", key, faults=(1,)) == "WriteFailed"
        assert use("start", key) == tag("Started", first)
        assert use("start", key) == "Active"
        assert use("status", first) == "Running"
        assert use("request_cancel", first, faults=(1,)) == "WriteFailed"
        assert use("status", first) == "Running"
        assert use("request_cancel", first) == tag("Recorded", "CancellationRequested")
        assert use("request_cancel", first) == tag("Unchanged", "CancellationRequested")
        assert use("start", key) == "Active"
        assert use("finish", first, "Failure", faults=(1,)) == "WriteFailed"
        assert use("status", first) == "CancellationRequested"
        assert use("finish", first, "Failure") == tag("Recorded", "Cancelled")
        assert use("finish", first, "Success") == tag("Unchanged", "Cancelled")
        assert use("start", key) == tag("Started", second)
        assert use("status", first) == "Stale"
        assert use("request_cancel", first) == tag("Unchanged", "Stale")
        assert use("finish", first, "Success") == tag("Unchanged", "Stale")
        assert use("status", second) == "Running"
        assert use("finish", second, "Failure") == tag("Recorded", "Failed")
        assert use("request_cancel", second) == tag("Unchanged", "Failed")

        # The cell stays exact across the signed machine-word boundary.
        generation = 2**160
        large_key = key + 1
        assert call(host, store, "atomic.store", large_key, 8 * generation + 3) is True
        large = tag("Ref", large_key, generation + 1)
        assert use("start", large_key) == tag("Started", large)
        assert use("status", large) == "Running"
        assert use("finish", large, "Success") == tag("Recorded", "Succeeded")

        assert call(host, store, "atomic.store", key, 15) is True
        assert use("status", second) == "Invalid"
        assert use("start", key) == "Invalid"
        assert use("request_cancel", second) == tag("Unchanged", "Invalid")
        assert use("finish", second, "Failure") == tag("Unchanged", "Invalid")
        assert call(host, store, "atomic.load", key) == 15

    checkpoint_states = set()
    terminal_states = set()
    for entry, seed, faults in (
        ("probe.observe", 1, ()), ("probe.observe", 3, ()),
        ("probe.race", 1, ()), ("probe.race", 3, ()),
        ("probe.race", 1, (1,)), ("probe.race", 3, (1,)),
    ):
        captured = None
        for host in live:
            store.unlink(missing_ok=True)
            assert call(host, store, "task.start", key) == tag("Started", first)
            run = call(host, store, entry, first, seed=seed, faults=faults, trace=True)
            assert captured is None or run == captured
            captured = run
            cancel, worker = run["result"]["values"]
            persisted = call(host, store, "task.status", first)
            first_lane = next(event["value"] for event in run["trace"] if event["call"] == "sim.schedule")
            if entry == "probe.observe":
                assert cancel == tag("Recorded", "CancellationRequested") and persisted == "CancellationRequested"
                assert worker == ("CancellationRequested" if first_lane == 0 else "Running")
                checkpoint_states.add(worker)
            elif not faults:
                if first_lane == 0:
                    assert cancel == tag("Recorded", "CancellationRequested")
                    assert worker == tag("Recorded", "Cancelled") and persisted == "Cancelled"
                else:
                    assert cancel == tag("Unchanged", "Succeeded")
                    assert worker == tag("Recorded", "Succeeded") and persisted == "Succeeded"
                terminal_states.add(persisted)
            elif first_lane == 0:
                assert cancel == "WriteFailed" and worker == tag("Recorded", "Succeeded")
                assert persisted == "Succeeded"
            else:
                assert worker == "WriteFailed" and cancel == tag("Recorded", "CancellationRequested")
                assert persisted == "CancellationRequested"
                assert call(host, store, "task.finish", first, "Success") == tag("Recorded", "Cancelled")
        recording.write_text(json.dumps(captured), encoding="utf-8")
        replay = request(entry, (first,), seed=seed, faults=faults, trace=True)
        for host in (*live, browser_host):
            assert invoke(host, "--replay", recording, request=replay) == captured
        event = next(event for event in captured["trace"] if event["call"] == "sim.save")
        event["value"] = not event["value"]
        recording.write_text(json.dumps(captured), encoding="utf-8")
        invoke(browser_host, "--replay", recording, request=replay, error=b"E_REPLAY_MISMATCH")
    assert checkpoint_states == {"Running", "CancellationRequested"}
    assert terminal_states == {"Succeeded", "Cancelled"}

    print(f"verified {obligations} obligations, cooperative cancellation, completion races and replay")
