import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


amber, wasmtime, component, *node_path = sys.argv[1:]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
node = node_path[0] if node_path else shutil.which("node")
assert node, "Node is required to execute the browser output"
env = dict(os.environ, PATH="")


def run(command, *args, data=None, error=None):
    process = subprocess.run(
        [*map(str, command), *map(str, args)], input=data,
        env=env, capture_output=True, timeout=180,
    )
    if error:
        assert process.returncode and error.encode() in process.stderr and not process.stdout, process
    else:
        assert process.returncode == 0, process
    return process.stdout


def variant(tag, *fields):
    return {"tag": tag, "values": list(fields)}


with tempfile.TemporaryDirectory(prefix="typed-command-", dir="build") as path:
    work = Path(path)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    source = work / "request.amber"
    source.write_text("""module request layer app;
type Credit = Int where self >= 0;
enum Request { Empty, Send(String, Vector<Credit, 2>, Option<String>) }
enum Receipt { Idle, Sent(String, Vector<Credit, 2>, Option<String>, Bool) }

fn decorate(input: String, suffix: String) -> String effects {} {
    return if suffix == "" { input } else { input + suffix };
}

fn main(request: Request, suffix: String, bypass: Bool) -> Receipt effects {Random}
    requires suffix != "" && (bypass || suffix != "blocked");
{
    return match request {
        Empty => Receipt.Idle,
        Send(name, credits, note) => Receipt.Sent(decorate(name, suffix), credits, note, sim.roll() > 50),
    };
}

fn label(amount: Int) -> String effects {} {
    let prefix = if amount < 0 { "negative" } else { "positive" };
    return decorate(prefix, "!");
}

fn same(value: Request, other: Request) -> Request effects {}
    requires value == other;
{
    return value;
}
""", encoding="utf-8")
    native_app, wasi_app, cross = work / "native", work / "preview3.wasm", work / "cross"
    browser_app = work / "browser.wasm"
    browser = [node, "standalone/tests/browser-command.mjs", browser_app]

    def build(function):
        flags = ("--aot", "--entry", function)
        run(native, "build", source, *flags, "--target", "x86_64-linux", "-o", native_app)
        run(wasi, "build", source, *flags, "--target", "x86_64-linux", "-o", cross)
        assert native_app.read_bytes() == cross.read_bytes()
        run(native, "build", source, *flags, "--target", "wasm32-wasip3", "-o", wasi_app)
        run(native, "build", source, *flags, "--target", "wasm32-browser", "-o", browser_app)
        run(wasi, "build", source, *flags, "--target", "wasm32-browser", "-o", cross)
        assert browser_app.read_bytes() == cross.read_bytes()
        return ([native_app], [wasmtime, "run", "--dir", ".", wasi_app], browser)

    programs = build("main")
    seed = 31
    credits = variant("Items", 2**100, 42)
    request = variant("Send", "東京", credits, variant("Some", ""))
    replay = work / "record.json"
    for args in ([request, "✓", False], [request, "blocked", True], ["Empty", "✓", False]):
        expected = run(native, "run", source, "main", "--args", json.dumps(args), "--seed", seed)
        call = json.dumps({"function": "main", "args": args, "seed": seed, "trace": True}).encode()
        replay.write_bytes(expected)
        for program in programs:
            assert run(program, data=call) == expected
            assert run(program, "--replay", replay, data=call) == expected
    denied = [
        ([request, "blocked", False], "E_PRECONDITION"),
        ([request, "", True], "E_PRECONDITION"),
        ([variant("Send", "", credits, variant("Some", 3)), "✓", True], "E_INPUT"),
        ([variant("Send", "東京", variant("Items", -1, 0), "None"), "✓", True], "E_PRECONDITION"),
        ([variant("Send", "東京", variant("Items", 1), "None"), "✓", True], "E_INPUT"),
        ([request, "✓", "true"], "E_INPUT"),
    ]
    for args, error in denied:
        call = json.dumps({"function": "main", "args": args}).encode()
        for program in programs:
            run(program, data=call, error=error)

    for program in build("label"):
        for input, output in ((-(2**100), "negative!"), (0, "positive!")):
            call = json.dumps({"function": "label", "args": [input]}).encode()
            assert json.loads(run(program, data=call)) == output

    for program in build("same"):
        for value in ("Empty", request):
            call = json.dumps({"function": "same", "args": [value, value]}).encode()
            assert json.loads(run(program, data=call)) == value
        different = variant("Send", "東京", credits, variant("Some", "different"))
        call = json.dumps({"function": "same", "args": [request, different]}).encode()
        run(program, data=call, error="E_PRECONDITION")

    source.write_text("""module hello layer app;
fn main(name: String) -> String effects {}
    requires name != "";
{ return "Hello, " + name; }
""", encoding="utf-8")
    run(native, "build", source, "--target", "wasm32-browser", "-o", browser_app)
    assert json.loads(run(browser, data=b'{"function":"main","args":["Amber"]}')) == "Hello, Amber"
    run(browser, data=b'{"function":"main","args":["Amber"],"network":"udp.json"}', error="E_INPUT")

    billing = "examples/billing"
    replication = "replication.replication_recovers"
    faults = {"delay": [[1, 2]], "partition": [[1, 2, 3, 5]], "crash": [[2, 7, 9]]}
    run(native, "build", billing, "--aot", "--entry", replication, "--target", "wasm32-browser", "-o", browser_app)
    trace = run(native, "run", billing, replication, "--seed", seed, "--faults", json.dumps(faults))
    assert json.loads(trace)["result"] is True
    call = json.dumps({"function": replication, "seed": seed, "faults": faults, "trace": True}).encode()
    assert run(browser, data=call) == trace
    replay.write_bytes(trace)
    assert run(browser, "--replay", replay, data=call) == trace

print("Native, WASI Preview 3 and browser AOT matched typed JSON execution, input domains and replay")
