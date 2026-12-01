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
    assert run.returncode == 0, (command, run.stdout[:500], run.stderr[:1800])
    return json.loads(run.stdout) if run.stdout else None


def request(name, args, seed, trace, faults):
    return json.dumps({"function": name, "args": args, "seed": seed, "trace": trace, "faults": {"write": faults}}).encode()


def call(host, storage, name, *args, seed=1, trace=False, faults=(), error=None):
    return invoke(host, "--storage", storage, request=request(name, args, seed, trace, faults), error=error)


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def snapshot(path):
    entries = json.loads(path.read_text(encoding="utf-8"))["entries"]
    return {int(key): int(value) for key, value in entries}


source = """module probe layer app;

fn two_senders(base: Int, one: Int, two: Int) -> Pair<channel.Send, channel.Send> effects { Schedule, Storage } {
  return parallel {
    return channel.try_send(base, one);
  } and {
    return channel.try_send(base, two);
  };
}

fn set_header(base: Int, raw: Int) -> Bool effects { Storage } {
  return sim.save(base, raw);
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-channel-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["channel"],
        "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Schedule", "Storage"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "channel.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    assert invoke(native, "lint", project, "--cache", cache, "--json")["ok"]
    image = work / "channel.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)
    executable = work / f"channel{suffix}"
    preview3 = work / "channel.component.wasm"
    browser = work / "channel.wasm"
    for compiler, kind, output in (
        (native, target, executable), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    live = ([*native, "run-ir", image.as_posix()], [str(executable.resolve())],
            [wasmtime, "run", "--dir", ".", str(preview3.resolve())])
    browser_host = [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]
    key = -(2**162)
    values = (0, 2**319 + 65, -(2**239 + 27))
    for index, host in enumerate(live):
        store = work / f"fifo-{index}.json"

        def use(name, *args, **options):
            return call(host, store, f"channel.{name}", key, *args, **options)

        assert use("try_receive") == "Missing"
        assert use("try_send", values[0]) == "Missing"
        assert use("close") == "Missing"
        use("open", 0, error=b"E_PRECONDITION")
        use("open", 2**32, error=b"E_PRECONDITION")
        assert use("open", 2, faults=(1,)) == "WriteFailed"
        assert use("open", 2) == "Created"
        initialized = snapshot(store)
        assert use("open", 4) == "Occupied" and snapshot(store) == initialized
        assert use("try_receive") == "Empty"

        assert use("try_send", values[1], faults=(1,)) == "WriteFailed" and snapshot(store) == initialized
        assert use("try_send", values[1], faults=(2,)) == "WriteFailed"
        assert snapshot(store) == {**initialized, key + 1: values[1]}
        assert use("try_receive") == "Empty"
        assert use("try_send", values[0]) == "Sent"
        assert use("try_send", values[1]) == "Sent"
        full = snapshot(store)
        assert use("try_send", 81) == "Full" and snapshot(store) == full
        assert use("try_receive", faults=(1,)) == "WriteFailed" and snapshot(store) == full
        assert use("try_receive") == tag("Received", values[0])
        assert use("try_send", values[2]) == "Sent"
        wrapped = snapshot(store)
        assert wrapped[key + 1] == values[2] and wrapped[key + 2] == values[1]

        assert use("close", faults=(1,)) == "WriteFailed" and snapshot(store) == wrapped
        assert use("close") == "Closed"
        closed = snapshot(store)
        assert use("close") == "Closed" and snapshot(store) == closed
        assert use("try_send", 81) == "Closed" and snapshot(store) == closed
        assert use("try_receive") == tag("Received", values[1])
        assert use("try_receive") == tag("Received", values[2])
        assert use("try_receive") == "Closed"

        neighbor = key + 3
        assert call(host, store, "channel.open", neighbor, 1) == "Created"
        for value in values:
            assert call(host, store, "channel.try_send", neighbor, value) == "Sent"
            assert call(host, store, "channel.try_receive", neighbor) == tag("Received", value)
        assert use("try_receive") == "Closed"

        assert call(host, store, "probe.set_header", key, 42) is True
        bad = snapshot(store)
        assert use("try_send", 81) == "Invalid"
        assert use("try_receive") == "Invalid"
        assert use("close") == "Invalid" and snapshot(store) == bad

    capture_file = work / "parallel.json"
    store = work / "parallel-state.json"
    seen_orders = set()
    for seed, faults in ((1, ()), (3, ()), (1, (2,)), (3, (2,))):
        captured = None
        for host in live:
            store.unlink(missing_ok=True)
            assert call(host, store, "channel.open", key, 2) == "Created"
            run = call(host, store, "probe.two_senders", key, *values[1:], seed=seed, faults=faults, trace=True)
            assert captured is None or run == captured
            captured = run
            payloads = tuple(event["arguments"][1] for event in run["trace"]
                             if event["call"] == "sim.save" and event["arguments"][0] != key)
            assert sorted(payloads) == sorted(values[1:])
            if faults:
                assert sorted(run["result"]["values"]) == ["Sent", "WriteFailed"]
                expected = payloads[1:]
            else:
                assert run["result"] == tag("Both", "Sent", "Sent")
                seen_orders.add(payloads)
                expected = payloads
            for value in expected:
                assert call(host, store, "channel.try_receive", key) == tag("Received", value)
            assert call(host, store, "channel.try_receive", key) == "Empty"
        capture_file.write_text(json.dumps(captured), encoding="utf-8")
        replay_request = request("probe.two_senders", (key, *values[1:]), seed, True, faults)
        for host in (*live, browser_host):
            assert invoke(host, "--replay", capture_file, request=replay_request) == captured
        write = next(event for event in captured["trace"] if event["call"] == "sim.save")
        write["arguments"][1] += 1
        capture_file.write_text(json.dumps(captured), encoding="utf-8")
        invoke(browser_host, "--replay", capture_file, request=replay_request, error=b"E_REPLAY_MISMATCH")
    assert len(seen_orders) == 2

    print(f"verified {obligations} obligations, FIFO order, fault-safe publication and scheduled replay")
