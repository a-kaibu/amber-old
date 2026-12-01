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


def request(name, args, seed=1, faults=(), trace=False):
    return json.dumps({
        "function": name, "args": args, "seed": seed, "faults": {"write": faults}, "trace": trace,
    }).encode()


def call(host, storage, name, *args, **options):
    return invoke(host, "--storage", storage, request=request(name, args, **options))


def tag(name, *values):
    return {"tag": name, "values": list(values)}


source = """module probe layer app;

enum Outcome { Released, Deferred(sync.Deferred), Busy, Invalid, WriteFailed, NotOwner }

private fn finish(entered: sync.Acquire) -> Outcome effects { Storage } {
  return match (entered) {
    Acquired(guard) => match (sync.release(guard, true)) {
      Released => Outcome.Released,
      Retry(pending) => Outcome.Deferred(sync.defer_release(pending)),
      NotOwner => Outcome.NotOwner,
    },
    Busy => Outcome.Busy,
    Invalid => Outcome.Invalid,
    WriteFailed => Outcome.WriteFailed,
  };
}

fn cycle(key: Int) -> Outcome effects { Storage } {
  return finish(sync.try_lock(key));
}

private fn transfer(entered: sync.Acquire) -> Outcome effects {} {
  return match (entered) {
    Acquired(guard) => Outcome.Deferred(sync.defer_release(guard)),
    Busy => Outcome.Busy,
    Invalid => Outcome.Invalid,
    WriteFailed => Outcome.WriteFailed,
  };
}

private fn transfer_both(first: sync.Acquire, second: sync.Acquire) -> Pair<Outcome, Outcome> effects {} {
  let left = transfer(first);
  let right = transfer(second);
  return Pair::<Outcome, Outcome>.Both(left, right);
}

fn contend(key: Int) -> Pair<Outcome, Outcome> effects { Schedule, Storage } {
  let attempts = parallel {
    return sync.try_lock(key);
  } and {
    return sync.try_lock(key);
  };
  return match (attempts) { Both(first, second) => transfer_both(first, second), };
}
"""

invalid = (
    ("fn fabricate() -> sync.Guard effects {} { return sync.Guard.Held(9, 1); }", b"E_PROTOCOL_ACTION"),
    ("fn call_private() -> sync.Guard effects {} { return sync.mint(9, 1); }", b"E_MODULE"),
    ("fn drop(guard: sync.Guard) -> Bool effects {} { return true; }", b"E_LINEAR_UNUSED"),
    ("""fn duplicate(guard: sync.Guard) -> Pair<sync.Deferred, sync.Deferred> effects {} {
  let first = sync.defer_release(guard);
  let second = sync.defer_release(guard);
  return Pair::<sync.Deferred, sync.Deferred>.Both(first, second);
}""", b"E_LINEAR_USED"),
)

with tempfile.TemporaryDirectory(prefix="stdlib-sync-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["sync"],
        "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Schedule", "Storage"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "sync.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    assert invoke(native, "lint", project, "--cache", cache, "--json")["ok"]
    report = invoke(native, "protocols", project)["protocols"]["sync.GuardOwnership"]
    assert report["start"] == "sync.mint" and report["finishes"] == {"sync.unpack": "Guard"}
    image = work / "sync.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)
    executable = work / f"sync{suffix}"
    preview3 = work / "sync.component.wasm"
    browser = work / "sync.wasm"
    for compiler, kind, output in (
        (native, target, executable), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    bad = project / "bad.amber"
    for fragment, error in invalid:
        bad.write_text("module bad layer app;\n" + fragment + "\n", encoding="utf-8")
        invoke(native, "check", project, "--cache", cache, error=error)
    bad.unlink()

    live = ([*native, "run-ir", image.as_posix()], [str(executable.resolve())],
            [wasmtime, "run", "--dir", ".", str(preview3.resolve())])
    browser_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    storage = work / "state.json"
    tape = work / "recording.json"
    key = -(2**114)
    start = 2**190
    for host in live:
        storage.unlink(missing_ok=True)

        def use(name, *args, **options):
            return call(host, storage, name, *args, **options)

        assert use("atomic.store", key, start) is True
        assert use("probe.cycle", key, faults=(1,)) == "WriteFailed"
        assert use("atomic.load", key) == start
        retried = use("probe.cycle", key, faults=(2,), trace=True)
        assert retried["result"] == "Released"
        assert [event["value"] for event in retried["trace"] if event["call"] == "sim.save"] == [True, False, True]
        assert use("atomic.load", key) == start + 2
        first = tag("Ticket", key, start + 3)
        assert use("probe.cycle", key, faults=(2, 3)) == tag("Deferred", first)
        assert use("atomic.load", key) == start + 3
        assert use("probe.cycle", key) == "Busy"
        assert use("sync.recover", first, faults=(1,)) == "WriteFailed"
        assert use("atomic.load", key) == start + 3
        assert use("sync.recover", first) == "Released"
        second = tag("Ticket", key, start + 5)
        assert use("probe.cycle", key, faults=(2, 3)) == tag("Deferred", second)
        assert use("sync.recover", first) == "NotOwner"
        assert use("atomic.load", key) == start + 5
        assert use("sync.recover", second) == "Released"
        assert use("probe.cycle", key) == "Released"
        assert use("atomic.load", key) == start + 8
        assert use("atomic.store", key, -1) is True
        assert use("probe.cycle", key) == "Invalid"
        assert use("atomic.load", key) == -1

    winners = set()
    for seed, faults in ((1, ()), (3, ()), (1, (1,)), (3, (1,))):
        recorded = None
        for host in live:
            storage.unlink(missing_ok=True)
            result = call(host, storage, "probe.contend", key, seed=seed, faults=faults, trace=True)
            assert recorded is None or result == recorded
            recorded = result
            sides = result["result"]["values"]
            ticket = tag("Ticket", key, 1)
            pending = tag("Deferred", ticket)
            winner = sides.index(pending)
            assert sides[1 - winner] == ("WriteFailed" if faults else "Busy")
            if not faults:
                winners.add(winner)
            assert call(host, storage, "atomic.load", key) == 1
            assert call(host, storage, "sync.recover", ticket) == "Released"
            assert call(host, storage, "atomic.load", key) == 2
        tape.write_text(json.dumps(recorded), encoding="utf-8")
        replay = request("probe.contend", (key,), seed=seed, faults=faults, trace=True)
        for host in (*live, browser_host):
            assert invoke(host, "--replay", tape, request=replay) == recorded
        write = next(event for event in recorded["trace"] if event["call"] == "sim.save")
        write["value"] = not write["value"]
        tape.write_text(json.dumps(recorded), encoding="utf-8")
        invoke(browser_host, "--replay", tape, request=replay, error=b"E_REPLAY_MISMATCH")
    assert winners == {0, 1}
    assert invoke(browser_host, request=request("probe.cycle", (key,), faults=(2,))) == "Released"

    print(f"verified {obligations} obligations, linear lock ownership, release recovery and replay")
