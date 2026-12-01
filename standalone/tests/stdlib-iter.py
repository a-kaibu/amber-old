import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=180)
    if error:
        assert run.returncode != 0 and error in run.stderr, (command, run.stdout, run.stderr)
        return None
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:800])
    return json.loads(run.stdout) if run.stdout else None


def call(host, name, *args, error=None):
    request = json.dumps({"function": name, "args": args}).encode()
    return invoke(host, request=request, error=error)


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def span(first, stride, count):
    return tag("Span", first, stride, count)


def check_iteration(host, start, stop, stride):
    values = list(range(start, stop, stride))
    cursor = span(start, stride, len(values))
    assert call(host, "iter.range", start, stop, stride) == tag("Some", cursor)
    assert call(host, "iter.remaining", cursor) == len(values)
    for index, expected in enumerate(values):
        tail = span(expected + stride, stride, len(values) - index - 1)
        assert call(host, "iter.next", cursor) == tag("Some", tag("Both", expected, tail))
        cursor = tail
    assert call(host, "iter.next", cursor) == "None"


def check_split(host, first, stride, count, prefix):
    cursor = span(first, stride, count)
    boundary = first + prefix * stride
    expected = tag("Both", span(first, stride, prefix), span(boundary, stride, count - prefix))
    assert call(host, "iter.split_at", cursor, prefix) == expected


with tempfile.TemporaryDirectory(prefix="stdlib-iter-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"layers":{"app":{"depends_on":["stdlib"],"effects":[]}},"stdlib":["iter"]}',
        encoding="utf-8",
    )
    (project / "probe.amber").write_text(
        """module probe layer app;
fn make_range(start: Int, stop: Int, stride: Int) -> Option<iter.Range> effects {} {
  return iter.range(start, stop, stride);
}
""",
        encoding="utf-8",
    )
    certificate = work / "iter.proof"
    cache = work / "cache"
    proved = invoke(native, "certify", project, certificate, "--cache", cache)["proved"]
    assert proved > 0 and invoke(wasi, "audit", project, certificate)["certified"] == proved
    assert invoke(native, "run", project, "iter.range", "--args", "[-5,2,3]")["result"] == tag(
        "Some", span(-5, 3, 3)
    )
    candidate = work / "iter.go"
    invoke(native, "emit-go", project, candidate)
    equivalence = invoke(native, "validate-go", project, candidate, "--strict")
    assert len(equivalence["verified"]) == 6 and not equivalence["unverified"]
    assert invoke(wasi, "validate-go", project, candidate, "--strict") == equivalence

    exe = work / ("iter.exe" if windows else "iter")
    preview3 = work / "iter.component.wasm"
    browser = work / "iter.wasm"
    for compiler, target_name, output in (
        (native, target, exe),
        (wasi, "wasm32-wasip3", preview3),
        (native, "wasm32-browser", browser),
    ):
        invoke(compiler, "build", project, "--aot", "--cache", cache, "--target", target_name, "-o", output)

    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(preview3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )
    for app in hosts:
        check_iteration(app, -5, 2, 3)
        check_iteration(app, 6, -3, -3)
        check_iteration(app, 4, 4, 2)
        check_iteration(app, 1, 7, -2)
        check_iteration(app, 1, 2, 10)
        assert call(app, "probe.make_range", 3, 1, 2) == tag("Some", span(3, 2, 0))
        assert call(app, "iter.range", 3, 1, 0) == "None"
        call(app, "iter.remaining", span(3, 0, 1), error=b"E_PRECONDITION")
        call(app, "iter.remaining", span(3, 1, -1), error=b"E_PRECONDITION")

        large_count, stride = 2**139, 2**98
        for sign in (-1, 1):
            first, step = -sign * 2**210, sign * stride
            end = first + large_count * step
            assert call(app, "iter.range", first, end, step) == tag("Some", span(first, step, large_count))
            assert call(app, "iter.range", first, end + sign, step) == tag("Some", span(first, step, large_count + 1))
            cursor = span(first, step, large_count)
            assert call(app, "iter.nth", cursor, -1) == "None"
            assert call(app, "iter.nth", cursor, large_count) == "None"
            assert call(app, "iter.nth", cursor, large_count - 1) == tag("Some", end - step)
            for prefix in (0, large_count // 2, large_count):
                check_split(app, first, step, large_count, prefix)
            call(app, "iter.split_at", cursor, -1, error=b"E_PRECONDITION")
            call(app, "iter.split_at", cursor, large_count + 1, error=b"E_PRECONDITION")

print(f"Integer iterators agree across IR and three AOT backends ({proved} audited obligations).")
