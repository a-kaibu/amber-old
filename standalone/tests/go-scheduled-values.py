import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    run = subprocess.run(command, capture_output=True, env=environment, timeout=150)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return run.stderr
    assert run.returncode == 0, (command, run.stdout[:500], run.stderr[:2000])
    return json.loads(run.stdout) if run.stdout else None


source = """module values layer app;

type Count = Int where self >= 0;
enum Ticket { Held(Count), Released }

fn scalar(key: Int) -> Pair<Int, String> effects { Schedule, Storage } {
  return parallel {
    return sim.load(key);
  } and {
    let wrote = sim.save(key, 5);
    return if (wrote) { "done" } else { "retry" };
  };
}

fn local(value: Count) -> Bool effects { Schedule } {
  let joined = parallel {
    let ticket = Ticket.Held(value);
    return ticket;
  } and {
    return Vector::<Int, 2>.Items(3, 5);
  };
  return match (joined) {
    Both(ticket, values) => match (ticket) {
      Held(held) => held == value && at(values, 0) == 3,
      Released => false,
    },
  };
}

fn nominal(value: Count) -> Pair<Count, String> effects { Schedule } {
  return parallel {
    return value;
  } and {
    return "nominal";
  };
}

fn nested(key: Int) -> Pair<Pair<Int, Bool>, String> effects { Schedule, Storage } {
  return parallel {
    return parallel {
      return sim.load(key);
    } and {
      return sim.save(key, 5);
    };
  } and {
    return "outer";
  };
}
"""

stdlib_sample = """module work layer app;

fn race(key: Int, value: Int) -> Pair<atomic.Exchange, atomic.Update> effects { Schedule, Storage } {
  return parallel {
    return atomic.compare_exchange(key, 0, value);
  } and {
    return atomic.fetch_add(key, 2);
  };
}
"""

task_channel_sample = """module work layer app;

fn cancel_or_finish(handle: task.Handle) -> Pair<task.Update, task.Update> effects { Schedule, Storage } {
  return parallel {
    return task.request_cancel(handle);
  } and {
    return task.finish(handle, task.Outcome.Success);
  };
}

fn transfer(base: Int, value: Int) -> Pair<channel.Send, channel.Receive> effects { Schedule, Storage } {
  return parallel {
    return channel.try_send(base, value);
  } and {
    return channel.try_receive(base);
  };
}
"""

with tempfile.TemporaryDirectory(prefix="go-scheduled-values-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    amber_source = work / "values.amber"
    amber_source.write_text(source, encoding="utf-8")
    reference = work / "reference.go"
    candidate = work / "candidate.go"
    invoke(native, "emit-go", amber_source, reference)
    code = reference.read_text(encoding="utf-8")
    write = 'amber_storage.Save(a_key, amber.Integer("5"))'
    nominal = 'amber_sim.Parallel("Pair$<Count,String>"'
    nominal_return = f"return {nominal}"
    outer = 'return "outer"'
    assert code.count(write) == 2 and code.count(nominal) == 1 and code.count(outer) == 1
    for host in (native, wasi):
        report = invoke(host, "validate-go", amber_source, reference, "--strict")
        assert report["unverified"] == {}
        assert set(report["verified"]) == {"a_scalar", "a_local", "a_nominal", "a_nested"}
        equivalent = 'amber_storage.Save(a_key, amber.Add(amber.Integer("5"), amber.Integer("0")))'
        candidate.write_text(code.replace(write, equivalent), encoding="utf-8")
        assert invoke(host, "validate-go", amber_source, candidate, "--strict") == report
        for original, replacement, error in (
            (write, 'amber_storage.Save(a_key, amber.Integer("6"))', b"E_GO_EQUIVALENCE"),
            (outer, 'return "changed"', b"E_GO_EQUIVALENCE"),
            (outer, 'return amber.Integer("1")', b"lane return type differs"),
            (nominal, 'amber_sim.Parallel("Pair$<Int,String>"', b"E_GO_UNVERIFIED"),
            (
                nominal_return,
                '_ = amber.Div(amber.Integer("1"), amber.Integer("0"))\n' + nominal_return,
                b"E_GO_EQUIVALENCE",
            ),
        ):
            candidate.write_text(code.replace(original, replacement, 1), encoding="utf-8")
            invoke(host, "validate-go", amber_source, candidate, "--strict", error=error)

    project = work / "stdlib-project"
    project.mkdir()
    policy = {
        "stdlib": ["atomic"],
        "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Schedule", "Storage"]}},
    }
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "work.amber").write_text(stdlib_sample, encoding="utf-8")
    invoke(native, "emit-go", project, reference)
    code = reference.read_text(encoding="utf-8")
    increment = 'atomic_fetch_add(amber_storage, a_key, amber.Integer("2"))'
    assert code.count(increment) == 1
    candidate.write_text(code.replace(increment, increment.replace('"2"', '"7"')), encoding="utf-8")
    for host in (native, wasi):
        report = invoke(host, "validate-go", project, reference, "--strict")
        assert report["unverified"] == {}
        assert len(report["verified"]) == 6
        assert any(name.endswith("work_race") for name in report["verified"])
        invoke(host, "validate-go", project, candidate, "--strict", error=b"E_GO_EQUIVALENCE")

    policy["stdlib"] = ["task", "channel"]
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "work.amber").write_text(task_channel_sample, encoding="utf-8")
    invoke(native, "emit-go", project, reference)
    expected = invoke(native, "validate-go", project, reference, "--strict")
    assert invoke(wasi, "validate-go", project, reference, "--strict") == expected
    assert expected["unverified"] == {}
    for suffix in ("work_cancel_or_finish", "work_transfer"):
        assert any(name.endswith(suffix) for name in expected["verified"])

    code = reference.read_text(encoding="utf-8")
    payload = 'channel_try_send(amber_storage, a_base, a_value) }'
    assert code.count(payload) == 1
    candidate.write_text(
        code.replace(payload, payload.replace("a_value", 'amber.Add(a_value, amber.Integer("1"))')),
        encoding="utf-8",
    )
    native_model = invoke(native, "validate-go", project, candidate, "--strict", error=b"E_GO_EQUIVALENCE:")
    wasi_model = invoke(wasi, "validate-go", project, candidate, "--strict", error=b"E_GO_EQUIVALENCE:")
    # Windows and WASI may use different line endings.
    assert native_model.splitlines() == wasi_model.splitlines()
    assert b"_work_transfer" in native_model and b"sat" in native_model.splitlines()
    for argument in (b"a_base", b"a_value"):
        assert b"(define-fun " + argument + b" () Int " in native_model

    print("typed parallel traces and channel counterexamples agree on native and Preview 3")
