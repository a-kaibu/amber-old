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
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    if error is not None:
        assert result.returncode != 0 and error in result.stderr, (command, result.stdout, result.stderr)
        return None
    assert result.returncode == 0, (command, result.stdout[:400], result.stderr[:1400])
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *args, error=None):
    request = json.dumps({"function": name, "args": args}).encode()
    return invoke(host, request=request, error=error)


def histogram(lower, upper, below, within, above):
    return {"tag": "Buckets", "values": [lower, upper, below, within, above]}


with tempfile.TemporaryDirectory(prefix="stdlib-metrics-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["metrics"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text("""module probe layer app;

fn track(value: Int) -> metrics.Histogram effects {} {
  return metrics.observe(metrics.histogram(-3, 9), value);
}
""", encoding="utf-8")
    proof = work / "metrics.proof"
    cache = work / "cache"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations
    assert invoke(native, "lint", project, "--cache", cache, "--json")["ok"]
    image = work / "metrics.ir"
    invoke(native, "emit-core", project, image, "--cache", cache)
    executable = work / f"metrics{suffix}"
    preview3 = work / "metrics.component.wasm"
    browser = work / "metrics.wasm"
    for compiler, kind, output in (
        (native, target, executable), (wasi, "wasm32-wasip3", preview3), (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", kind, "-o", output)

    hosts = (
        [*native, "run-ir", image.as_posix()],
        [str(executable.resolve())],
        [wasmtime, "run", str(preview3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )
    huge = 10**90
    error = b"E_PRECONDITION"
    for host in hosts:
        assert call(host, "metrics.counter_add", huge, 1) == huge + 1
        assert call(host, "metrics.counter_add", 0, 0) == 0
        call(host, "metrics.counter_add", 1, -1, error=error)
        current = call(host, "metrics.histogram", -3, 9)
        assert current == histogram(-3, 9, 0, 0, 0)
        for value in (-huge, -4, -3, 0, 8, 9, huge):
            current = call(host, "metrics.observe", current, value)
        assert current == histogram(-3, 9, 2, 3, 2)
        assert call(host, "probe.track", -3) == histogram(-3, 9, 0, 1, 0)
        assert call(host, "metrics.count", current) == 7
        other = histogram(-3, 9, huge, 4, 5)
        combined = histogram(-3, 9, huge + 2, 7, 7)
        assert call(host, "metrics.merge", current, other) == {"tag": "Some", "values": [combined]}
        assert call(host, "metrics.merge", other, current) == {"tag": "Some", "values": [combined]}
        assert call(host, "metrics.count", combined) == huge + 16
        assert call(host, "metrics.merge", current, histogram(-4, 9, 3, 0, 0)) == "None"
        invalid = histogram(0, 0, 1, 2, 3)
        assert call(host, "metrics.merge", invalid, invalid) == "None"
        call(host, "metrics.histogram", 9, 9, error=error)
        call(host, "metrics.observe", invalid, 0, error=error)
        call(host, "metrics.count", invalid, error=error)
        call(host, "metrics.count", histogram(-3, 9, -1, 0, 0), error=error)

    print(f"verified {obligations} proof obligations, exact counters, histogram boundaries and merging")
