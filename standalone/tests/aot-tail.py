import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, target, *preview = sys.argv[1:]
native = [str(Path(amber).resolve())]
environment = {**os.environ, "PATH": ""}

source = """module tail_calls layer app;

private fn first(count: Int, left: Int, right: Int, label: String) -> Pair<Int, String> effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { Pair::<Int, String>.Both(left, label) }
  else { second(count - 1, right, left + 1, label) };
}

private fn second(count: Int, left: Int, right: Int, label: String) -> Pair<Int, String> effects {}
  decreases count;
  requires count >= 0;
{
  let name = label + "";
  return if (count == 0) { Pair::<Int, String>.Both(right, name) }
  else { first(count - 1, right + 2, left, name) };
}

fn walk(count: Int, left: Int, right: Int, label: String) -> Pair<Int, String> effects {}
  requires count >= 0;
{
  return first(count, left, right, label);
}

private fn fewer(count: Int, total: Int, label: String) -> Pair<Int, String> effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { Pair::<Int, String>.Both(total, label) }
  else { more(count - 1, total, 2, label) };
}

private fn more(count: Int, total: Int, increment: Int, label: String) -> Pair<Int, String> effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { Pair::<Int, String>.Both(total + increment, label) }
  else { fewer(count - 1, total + increment, label) };
}

fn mixed(count: Int, total: Int, label: String) -> Pair<Int, String> effects {}
  requires count >= 0;
{
  return fewer(count, total, label);
}
"""

wide_source = """module wide_tail_calls layer app;

private fn first(count: Int, a: Vector<Int, 251>, b: Vector<Int, 251>, c: Vector<Int, 251>, d: Vector<Int, 251>) -> Int effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { at(a, 0) }
  else { second(count - 1, b, c, d, a) };
}

private fn second(count: Int, a: Vector<Int, 251>, b: Vector<Int, 251>, c: Vector<Int, 251>, d: Vector<Int, 251>) -> Int effects {}
  decreases count;
  requires count >= 0;
{
  return if (count == 0) { at(a, 0) }
  else { first(count - 1, b, c, d, a) };
}

fn walk(count: Int, a: Vector<Int, 251>, b: Vector<Int, 251>, c: Vector<Int, 251>, d: Vector<Int, 251>) -> Int effects {}
  requires count >= 0;
{
  return first(count, a, b, c, d);
}
"""


def run(host, *arguments, request=None):
    result = subprocess.run(
        [*host, *(str(arg) for arg in arguments)], input=request, capture_output=True,
        env=environment, timeout=150,
    )
    assert result.returncode == 0, (host, arguments, result.returncode, result.stderr)
    return result.stdout


def check(host):
    initial = -(2**200)
    label = "Amber 日本"
    for name, args, expected in (
        ("walk", [0, initial, 42, label], initial),
        ("walk", [120_000, initial, 42, label], initial + 180_000),
        ("walk", [120_001, initial, 42, label], initial + 180_001),
        ("mixed", [35, initial, label], initial + 36),
    ):
        request = json.dumps({"function": name, "args": args}).encode()
        result = json.loads(run(host, request=request))
        assert result == {"tag": "Both", "values": [expected, label]}, (name, result, expected)


with tempfile.TemporaryDirectory(prefix="aot-tail-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    program = work / "tail.amber"
    program.write_text(source, encoding="utf-8")
    executable = work / ("tail.exe" if target.endswith("-windows") else "tail")
    run(native, "build", program, "--aot", "--target", target, "-o", executable)
    check([str(executable.resolve())])
    if preview:
        runtime, compiler = (str(Path(arg).resolve()) for arg in preview)
        component = work / "tail.component.wasm"
        host = [runtime, "run", "--dir", "."]
        run([*host, compiler], "build", program.as_posix(), "--aot",
            "--target", "wasm32-wasip3", "-o", component.as_posix())
        check([*host, component.as_posix()])
        program.write_text(wide_source, encoding="utf-8")
        run([*host, compiler], "build", program.as_posix(), "--aot",
            "--target", "wasm32-wasip3", "-o", component.as_posix())
        empty = {"tag": "Items", "values": [0] * 251}
        selected = -(2**200)
        values = {"tag": "Items", "values": [selected, *([0] * 250)]}
        request = json.dumps({"function": "walk", "args": [2001, empty, values, empty, empty]}).encode()
        assert json.loads(run(host, component.as_posix(), request=request)) == selected
    print(f"mutual tail recursion preserves results on {target}" + (" and WASI Preview 3" if preview else ""))
