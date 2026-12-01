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
    run = subprocess.run(command, capture_output=True, env=environment, timeout=120)
    if error is not None:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:1600])
    return json.loads(run.stdout) if run.stdout else None


source = """module measured layer domain;

private fn bump(value: Int) -> Int effects {}
  decreases 0;
  ensures result == value + 1;
{
  return value + 1;
}

fn calculate(value: Int) -> Int effects {} {
  return bump(value) + 2;
}

fn save_bump(key: Int) -> Bool effects { Storage } {
  let previous = sim.load(key);
  return sim.save(key, bump(previous));
}
"""

recursive = """module recursion layer domain;

fn repeat(count: Int) -> Int effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { 7 } else { 1 + repeat(count - 1) };
}

fn repeat_caller(count: Int) -> Int effects {}
  requires count >= 0;
{
  return repeat(count) + 2;
}

fn save_repeat(key: Int, count: Int) -> Bool effects { Storage }
  requires count >= 0;
{
  return sim.save(key, repeat(count));
}

fn progress(count: Int, value: Int) -> Int effects {}
  decreases count;
  requires count >= 0 && value >= 0;
{
  return if (count == 0) { 0 } else { 0 * progress(count - 1, value) };
}

fn even(count: Int) -> Bool effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { true } else { odd(count - 1) };
}

fn odd(count: Int) -> Bool effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { false } else { even(count - 1) };
}

fn unit(count: Int) -> Int effects {}
  decreases count;
  requires count >= 0;
  ensures result == 1;
{
  return if (count == 0) { 1 } else { 1 / unit(count - 1) };
}
"""

unresolved = """module unresolved layer domain;

fn unwind(count: Int, value: Int) -> Int effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { value } else { unwind(count - 1, value) };
}

fn read(count: Int, value: Int) -> Int effects {}
  requires count >= 0;
{
  return unwind(count, value);
}
"""

with tempfile.TemporaryDirectory(prefix="go-measured-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    amber_source = work / "measured.amber"
    amber_source.write_text(source, encoding="utf-8")
    generated = work / "generated.go"
    invoke(native, "emit-go", amber_source, generated)
    candidate = work / "candidate.go"
    code = generated.read_text(encoding="utf-8")
    helper = 'return amber.Add(a_value, amber.Integer("1"))'
    caller = 'return amber.Add(a_bump(a_value), amber.Integer("2"))'
    assert code.count(helper) == 1 and code.count(caller) == 1

    for host in (native, wasi):
        report = invoke(host, "validate-go", amber_source, generated, "--strict")
        assert report["unverified"] == {}
        assert set(report["verified"]) == {"a_bump", "a_calculate", "a_save_bump"}
        candidate.write_text(code.replace(helper, 'return amber.Add(amber.Integer("1"), a_value)'), encoding="utf-8")
        assert invoke(host, "validate-go", amber_source, candidate, "--strict") == report
        candidate.write_text(code.replace(helper, 'return amber.Add(a_value, amber.Integer("4"))'), encoding="utf-8")
        invoke(host, "validate-go", amber_source, candidate, "--strict", error=b"E_GO_EQUIVALENCE")
        candidate.write_text(code.replace(caller, 'return amber.Add(a_bump(a_value), amber.Integer("4"))'), encoding="utf-8")
        invoke(host, "validate-go", amber_source, candidate, "--strict", error=b"E_GO_EQUIVALENCE")

    amber_source.write_text(recursive, encoding="utf-8")
    invoke(native, "emit-go", amber_source, generated)
    code = generated.read_text(encoding="utf-8")
    decrease = 'amber.Sub(a_count, amber.Integer("1"))'
    recursive_call = f"a_progress({decrease}, a_value)"
    mutual_call = f"a_odd({decrease})"
    base = 'return amber.Integer("7")'
    assert all(code.count(fragment) == 1 for fragment in (recursive_call, mutual_call, base))
    for host in (native, wasi):
        report = invoke(host, "validate-go", amber_source, generated, "--strict")
        assert report["unverified"] == {}
        assert set(report["verified"]) == {
            "a_repeat", "a_repeat_caller", "a_save_repeat", "a_progress", "a_even", "a_odd", "a_unit",
        }
        equivalent = f'a_odd(amber.Add({decrease}, amber.Integer("0")))'
        candidate.write_text(code.replace(mutual_call, equivalent), encoding="utf-8")
        assert invoke(host, "validate-go", amber_source, candidate, "--strict") == report
        candidate.write_text(code.replace(base, 'return amber.Integer("8")'), encoding="utf-8")
        invoke(host, "validate-go", amber_source, candidate, "--strict", error=b"E_GO_EQUIVALENCE")
        # The return term is still zero. Only the lost decrease distinguishes this change.
        candidate.write_text(code.replace(recursive_call, "a_progress(a_count, a_value)"), encoding="utf-8")
        invoke(host, "validate-go", amber_source, candidate, "--strict", error=b"E_GO_EQUIVALENCE")
        invalid = f'a_progress({decrease}, amber.Integer("-1"))'
        candidate.write_text(code.replace(recursive_call, invalid), encoding="utf-8")
        invoke(host, "validate-go", amber_source, candidate, "--strict", error=b"E_GO_EQUIVALENCE")

    amber_source.write_text(unresolved, encoding="utf-8")
    invoke(native, "emit-go", amber_source, generated)
    code = generated.read_text(encoding="utf-8")
    assert code.count("return a_value") == 1
    candidate.write_text(code.replace("return a_value", "return amber.Mul(a_value, a_value)"), encoding="utf-8")
    for host in (native, wasi):
        report = invoke(host, "validate-go", amber_source, candidate)
        assert report["verified"] == []
        assert "a_unwind" in report["unverified"]
        assert report["unverified"]["a_read"] == "induction depends on unverified a_unwind"
        invoke(host, "validate-go", amber_source, candidate, "--strict", error=b"E_GO_UNVERIFIED")

    project = work / "task-project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["task"],
        "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Storage"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text("""module probe layer app;
fn read(handle: task.Handle) -> task.Status effects { Storage } {
  return task.status(handle);
}
""", encoding="utf-8")
    invoke(native, "emit-go", project, generated)
    task_report = invoke(native, "validate-go", project, generated, "--strict")
    assert invoke(wasi, "validate-go", project, generated, "--strict") == task_report
    assert not task_report["unverified"]
    for function in ("task_decode", "task_finish", "task_request_cancel", "probe_read"):
        assert any(name.endswith(function) for name in task_report["verified"])

    print("measured and recursive Go equivalence agree on native and Preview 3")
