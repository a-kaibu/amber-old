import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(path).resolve()) for path in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}

source = """module edit layer app;

type Digit = Int where 0 <= self && self < 10;

fn replace(values: Vector<Int, 3>, position: Index<3>, value: Int) -> Vector<Int, 3> effects {}
  ensures match (values) {
    Items(a, b, c) => result == Vector::<Int, 3>.Items(
      if (position == 0) { value } else { a },
      if (position == 1) { value } else { b },
      if (position == 2) { value } else { c }),
  };
{
  return Vector.replace_at(values, position, value);
}

private fn generic_replace<T>(values: Vector<T, 2>, position: Index<2>, value: T) -> Vector<T, 2> effects {} {
  return Vector.replace_at(values, position, value);
}

fn text_at(values: Vector<String, 2>, position: Index<2>, value: String) -> Vector<String, 2> effects {} {
  return generic_replace::<String>(values, position, value);
}

fn digit_at(values: Vector<Digit, 2>, position: Int, value: Int) -> Vector<Digit, 2> effects {}
  requires 0 <= position && position < 2 && 0 <= value && value < 10;
{
  return Vector.replace_at(values, position, value);
}

fn nested(values: Vector<Vector<Option<Int>, 1>, 2>, position: Index<2>,
    value: Vector<Option<Int>, 1>) -> Vector<Vector<Option<Int>, 1>, 2> effects {} {
  return Vector.replace_at(values, position, value);
}

fn retains_original(values: Vector<Int, 3>, position: Index<3>, value: Int) -> Bool effects {} {
  let original = at(values, position);
  let updated = Vector.replace_at(values, position, value);
  return original == at(values, position) && value == at(updated, position);
}

fn wide(values: Vector<Int, 256>, position: Index<256>, value: Int) -> Vector<Int, 256> effects {} {
  return Vector.replace_at(values, position, value);
}

fn wide_lookup(values: Vector<Int, 256>, position: Index<256>) -> Int effects {} {
  return at(values, position);
}

fn guarded_at(values: Vector<Int, 3>, position: Int, expected: Int) -> Int effects {}
  requires 0 <= position && position < 3;
  requires at(values, position) == expected;
  ensures result == at(values, position);
{
  return at(values, position);
}

fn wide_refined(values: Vector<Index<10>, 256>, position: Index<256>,
    value: Index<10>) -> Vector<Index<10>, 256> effects {} {
  return Vector.replace_at(values, position, value);
}

fn wide_optional(values: Vector<Option<Int>, 256>, position: Index<256>,
    value: Option<Int>) -> Vector<Option<Int>, 256> effects {} {
  return Vector.replace_at(values, position, value);
}

fn wide_optional_at(values: Vector<Option<Int>, 256>, position: Index<256>) -> Option<Int> effects {} {
  return at(values, position);
}

fn wide_concat(left: Vector<Int, 128>, right: Vector<Int, 128>) -> Vector<Int, 256> effects {} {
  return concat(left, right);
}

fn effect_order() -> Vector<Int, 3> effects {Clock, Random} {
  return Vector.replace_at(Vector::<Int, 3>.Items(sim.now(), 0, 0), sim.roll() % 3, sim.now());
}
"""


def invoke(host, *args, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=240)
    if error is not None:
        assert result.returncode != 0 and error in result.stderr, (args, result.stderr[:500])
        return None
    assert result.returncode == 0, (host, args, result.stdout[:400], result.stderr[:700])
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *args, trace=False, error=None):
    request = json.dumps({"function": "edit." + name, "args": args, "trace": trace, "seed": 123}).encode()
    return invoke(host, request=request, error=error)


def tag(name, *values):
    return {"tag": name, "values": list(values)}


with tempfile.TemporaryDirectory(prefix="vector-replace-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"layers":{"app":{"depends_on":[],"effects":["Clock","Random"]}}}', encoding="utf-8"
    )
    (project / "edit.amber").write_text(source, encoding="utf-8")
    certificate = work / "project.proof"
    cache = work / "proof-cache"
    obligations = invoke(native, "certify", project, certificate, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, certificate)["certified"] == obligations

    exe = work / ("edit.exe" if windows else "edit")
    p3 = work / "edit.component.wasm"
    browser = work / "edit.wasm"
    invoke(native, "build", project, "--aot", "--cache", cache, "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--aot", "--cache", cache, "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--aot", "--cache", cache, "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(p3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    ir = invoke(native, "run", project, "edit.effect_order", "--seed", "123")
    assert [entry["call"] for entry in ir["trace"]] == ["sim.now", "sim.roll", "sim.now"]
    first_clock, roll, second_clock = [entry["value"] for entry in ir["trace"]]
    values = [first_clock, 0, 0]
    values[roll % 3] = second_clock
    assert ir["result"] == tag("Items", *values)

    for host in hosts:
        assert call(host, "effect_order", trace=True) == ir
        initial = tag("Items", 11, 22, 33)
        for index in range(3):
            updated = [11, 22, 33]
            updated[index] = -5
            assert call(host, "replace", initial, index, -5) == tag("Items", *updated)
            assert call(host, "retains_original", initial, index, -5)
            assert call(host, "guarded_at", initial, index, 11 * (index + 1)) == 11 * (index + 1)
        call(host, "guarded_at", initial, -1, 11, error=b"E_PRECONDITION")
        call(host, "guarded_at", initial, 3, 33, error=b"E_PRECONDITION")
        call(host, "guarded_at", initial, 2, 11, error=b"E_PRECONDITION")
        assert call(host, "text_at", tag("Items", "first", "last"), 1, {"bytes": "ff00"}) == tag(
            "Items", "first", {"bytes": "ff00"}
        )
        assert call(host, "digit_at", tag("Items", 4, 7), 0, 9) == tag("Items", 9, 7)
        previous = tag("Items", "None")
        other = tag("Items", tag("Some", 8))
        new_item = tag("Items", tag("Some", -1))
        assert call(host, "nested", tag("Items", previous, other), 0, new_item) == tag("Items", new_item, other)
        full_width = tag("Items", *range(256))
        assert call(host, "wide", full_width, 255, -1) == tag("Items", *range(255), -1)
        call(host, "wide", full_width, 256, -1, error=b"E_PRECONDITION")
        assert call(host, "wide_lookup", full_width, 255) == 255
        assert call(host, "wide_concat", tag("Items", *range(128)), tag("Items", *range(128, 256))) == full_width
        digits = [i % 10 for i in range(256)]
        assert call(host, "wide_refined", tag("Items", *digits), 170, 9) == tag(
            "Items", *digits[:170], 9, *digits[171:]
        )
        digits[-1] = 10
        call(host, "wide_refined", tag("Items", *digits), 0, 9, error=b"E_PRECONDITION")
        options = ["None"] * 256
        original = tag("Some", -(2**100))
        options[0] = original
        replacement = tag("Some", 2**110 + 7)
        initial = tag("Items", *options)
        assert call(host, "wide_optional_at", initial, 0) == original
        assert call(host, "wide_optional_at", initial, 255) == "None"
        updated = call(host, "wide_optional", initial, 255, replacement)
        assert updated == tag("Items", *options[:255], replacement)
        assert call(host, "wide_optional", updated, 0, "None") == tag("Items", *options[1:], replacement)
        call(host, "wide_optional", initial, 256, replacement, error=b"E_PRECONDITION")

    candidate = work / "equivalent.go"
    invoke(native, "emit-go", project, candidate)
    actual = invoke(native, "validate-go", project, candidate, "--strict")
    assert actual == invoke(wasi, "validate-go", project, candidate, "--strict")
    go = candidate.read_text(encoding="utf-8")
    operation = "amber.VectorReplaceAt(a_values, a_position, a_value)"
    assert operation in go
    changed = work / "changed.go"
    for position in ('amber.Integer("0")', 'amber.Integer("3")'):
        changed.write_text(go.replace(operation, f"amber.VectorReplaceAt(a_values, {position}, a_value)", 1),
                           encoding="utf-8")
        invoke(native, "validate-go", project, changed, "--strict", error=b"E_GO_EQUIVALENCE")

    large = work / "large"
    large.mkdir()
    (large / "policy.json").write_text(
        '{"layers":{"app":{"depends_on":[],"effects":["Clock"]}}}', encoding="utf-8"
    )
    (large / "edit.amber").write_text(
        """module edit layer app;
fn echo(values: Vector<Pair<Int, Pair<Int, Int>>, 256>) -> Vector<Pair<Int, Pair<Int, Int>>, 256> effects {} {
  return values;
}

fn duplicate(values: Vector<Pair<Int, Pair<Int, Int>>, 128>) -> Vector<Pair<Int, Pair<Int, Int>>, 256> effects {} {
  return concat(values, values);
}

fn carry(values: Vector<Pair<Int, Pair<Int, Int>>, 256>, remaining: Int) -> Int effects {}
  decreases remaining;
  requires remaining >= 0;
{
  return if (remaining == 0) {
    match (at(values, 255)) { Both(value, rest) => value, }
  } else { carry(values, remaining - 1) };
}

fn timed(values: Vector<Pair<Int, Pair<Int, Int>>, 256>, remaining: Int) -> Int effects {Clock}
  requires remaining >= 0;
{
  let last = carry(values, remaining);
  return last + sim.now();
}
""", encoding="utf-8"
    )
    large_proof = work / "large.proof"
    large_cache = work / "large-cache"
    large_obligations = invoke(native, "certify", large, large_proof, "--cache", large_cache)["proved"]
    assert large_obligations > 0 and invoke(wasi, "audit", large, large_proof)["certified"] == large_obligations

    large_exe = work / ("large.exe" if windows else "large-command")
    large_wasi = work / "large.component.wasm"
    large_browser = work / "large.wasm"
    invoke(native, "build", large, "--aot", "--cache", large_cache, "--target", target, "-o", large_exe)
    invoke(wasi, "build", large, "--aot", "--cache", large_cache, "--target", "wasm32-wasip3", "-o", large_wasi)
    invoke(native, "build", large, "--aot", "--cache", large_cache, "--target", "wasm32-browser", "-o", large_browser)

    wide_items = [tag("Both", value, tag("Both", -value, 2**100)) for value in range(256)]
    large_input = tag("Items", *wide_items)
    args = json.dumps([large_input, 3], separators=(",", ":"))
    trace = invoke(native, "run", large, "edit.timed", "--seed", "123", "--args", args)
    assert [event["call"] for event in trace["trace"]] == ["sim.now"]
    assert trace["result"] == trace["trace"][0]["value"] + 255
    for host in (
        [str(large_exe.resolve())],
        [wasmtime, "run", str(large_wasi.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(large_browser.resolve())],
    ):
        assert call(host, "echo", large_input) == large_input
        assert call(host, "duplicate", tag("Items", *wide_items[:128])) == tag("Items", *(wide_items[:128] * 2))
        assert call(host, "timed", large_input, 3, trace=True) == trace
        assert call(host, "carry", large_input, 1200) == 255
        call(host, "carry", large_input, -1, error=b"E_PRECONDITION")

    single = work / "large-entry.wasm"
    invoke(native, "build", large, "--aot", "--cache", large_cache, "--entry", "edit.echo",
           "--target", "wasm32-browser", "-o", single)
    assert call([node, "standalone/tests/browser-command.mjs", str(single.resolve())], "echo", large_input) == large_input

    negative = work / "negative.amber"
    for case, error in (
        ("""fn bad(values: Vector<Int, 2>, index: Int) -> Bool effects {}
          requires index >= 0;
          requires at(values, index) == 0;
        { return true; }""", b"E_CONTRACT_SAFETY"),
        ("""fn bad(values: Vector<Int, 2>, index: Int) -> Bool effects {}
          ensures at(values, index) == 0;
        { return true; }""", b"E_CONTRACT_SAFETY"),
        ("""fn bad(values: Vector<Int, 256>, index: Int) -> Vector<Int, 256> effects {}
          requires index >= 0;
        { return Vector.replace_at(values, index, 0); }""", b"contract or call obligation failed"),
        ("""fn bad(values: Vector<Int, 2>, index: Int) -> Vector<Int, 2> effects {}
          requires index >= 0;
        { return Vector.replace_at(values, index, 0); }""", b"contract or call obligation failed"),
        ("""fn bad(values: Vector<Int, 2>, index: Int) -> Vector<Int, 2> effects {}
          requires index < 2;
        { return Vector.replace_at(values, index, 0); }""", b"contract or call obligation failed"),
        ("""fn bad(values: Vector<Index<10>, 1>, value: Int) -> Vector<Index<10>, 1> effects {}
        { return Vector.replace_at(values, 0, value); }""", b"contract or call obligation failed"),
        ("""fn bad(values: Vector<Int, 0>) -> Vector<Int, 0> effects {}
        { return Vector.replace_at(values, 0, 0); }""", b"E_INDEX"),
        ("""fn bad(values: Vector<Int, 1>) -> Vector<Int, 1> effects {}
        { return Vector.replace_at(values, 0, true); }""", b"expected Int"),
        ("""linear enum Ticket { Open(Int) }
        fn bad(values: Vector<Ticket, 1>, replacement: Ticket) -> Vector<Ticket, 1> effects {}
        { return Vector.replace_at(values, 0, replacement); }""", b"E_LINEAR_INDEX"),
    ):
        negative.write_text("module negative layer domain;\n" + case + "\n", encoding="utf-8")
        invoke(native, "check", negative, error=error)
    print(f"Vectors agree across IR, three AOT backends and Go validation ({obligations + large_obligations} audited obligations).")
