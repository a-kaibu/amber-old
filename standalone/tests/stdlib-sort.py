from itertools import permutations, product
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


def invoke(host, *arguments, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    run = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=240)
    assert run.returncode == 0, (command, run.stdout[:400], run.stderr[:1000])
    return json.loads(run.stdout) if run.stdout else None


def items(values):
    return {"tag": "Items", "values": list(values)}


def check(host, values):
    order = sorted(range(len(values)), key=values.__getitem__)
    for function, expected in (
        (f"int{len(values)}", [values[index] for index in order]),
        (f"indices{len(values)}", order),
    ):
        request = json.dumps({"function": f"sort.{function}", "args": [items(values)]}).encode()
        assert invoke(host, request=request) == items(expected), (function, values)


with tempfile.TemporaryDirectory(prefix="stdlib-sort-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"layers":{"app":{"depends_on":["stdlib"],"effects":[]}},"stdlib":["sort"]}',
        encoding="utf-8",
    )
    (project / "example.amber").write_text(
        """module example layer app;
fn sorted(values: Vector<Int, 4>) -> Vector<Int, 4> effects {} {
  return sort.int4(values);
}
""",
        encoding="utf-8",
    )
    certificate = work / "sort.proof"
    cache = work / "cache"
    proved = invoke(native, "certify", project, certificate, "--cache", cache)["proved"]
    assert proved > 0 and invoke(wasi, "audit", project, certificate)["certified"] == proved

    exe = work / ("sort.exe" if windows else "sort")
    preview3 = work / "sort.component.wasm"
    browser = work / "sort.wasm"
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
        for values in (
            (2**110, -(2**120)),
            (0, 0),
            (8, -20, 8),
            (-(2**100), 2**100, -(2**100)),
            (5, -3, -3, 1),
            (-2**120, 2**100, 0, 2**100),
            (9, 9, 9, 9),
        ):
            check(app, values)
        answer = invoke(app, request=b'{"function":"example.sorted","args":[{"tag":"Items","values":[3,2,1,0]}]}')
        assert answer == items(range(4))

    for size in (2, 3, 4):
        for values in permutations(range(size)):
            check(hosts[0], values)
        for values in product((-1, 1), repeat=size):
            check(hosts[0], values)

print(f"Stable sort agrees with the reference on native and Wasm AOT ({proved} audited obligations).")
