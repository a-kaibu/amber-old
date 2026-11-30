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


def run(command, *options, status=0, error=None):
    result = subprocess.run(
        [*map(str, command), *map(str, options)], input=b"",
        env=env, capture_output=True, timeout=120,
    )
    assert result.returncode == status, result
    if error:
        assert error.encode() in result.stderr and not result.stdout, result
    return result.stdout


def no_input(command):
    process = subprocess.Popen(
        list(map(str, command)), env=env, stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        # Leave stdin open so a command that waits for input times out.
        assert process.wait(timeout=30) == 0
        assert process.communicate() == (b"", b"")
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate()


def browser_status(path):
    script = """import { readFileSync } from 'node:fs';
const { instance } = await WebAssembly.instantiate(readFileSync(process.argv[1]));
if (instance.exports.main.length !== 0) process.exit(2);
process.stdout.write(String(instance.exports.main()));"""
    return run([node], "--input-type=module", "-e", script, path)


with tempfile.TemporaryDirectory(prefix="status-command-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    source = work / "status.amber"
    linux, preview3, browser = work / "native", work / "preview3.wasm", work / "browser.wasm"
    cross = work / "cross"
    machines = ([linux], [wasmtime, "run", "--dir", ".", preview3])
    js = [node, "standalone/tests/browser-command.mjs", browser]

    def build(code):
        source.write_text(code, encoding="utf-8")
        for target, path in zip(("x86_64-linux", "wasm32-wasip3", "wasm32-browser"), (linux, preview3, browser)):
            options = ("build", source, "--target", target)
            run(native, *options, "--aot", "-o", path)
            run(wasi, *options, "-o", cross)
            binary = path.read_bytes()
            assert binary == cross.read_bytes()
            assert b"amber-application-v1" not in binary

    effectful = """module status layer app;
fn main() -> Bool effects {Random, Storage}
    requires state(1) == 0;
{
    let saved = sim.save(1, sim.roll() + 1);
    return saved;
}
"""
    build(effectful)
    for machine in machines:
        no_input(machine)
    assert run(js) == b""
    assert browser_status(browser) == b"1"

    recording = work / "fault.json"
    recorded = run(native, "run", source, "main", "--seed", "31", "--faults", '{"write":[1]}')
    assert json.loads(recorded)["result"] is False
    recording.write_bytes(recorded)
    for machine in machines:
        assert run(machine, "--replay", recording, status=1) == b""
    run(js, "--replay", recording, status=1, error="Amber application returned false")

    reference = work / "reference.json"
    assert run(native, "run", source, "--storage", reference) == b""
    for index, machine in enumerate(machines):
        store = work / f"store-{index}.json"
        assert run(machine, "--storage", store) == b""
        assert store.read_bytes() == reference.read_bytes()
        run(machine, "--storage", store, status=1, error="E_PRECONDITION")
        assert store.read_bytes() == reference.read_bytes()

    build(effectful.replace("return saved;", "return !saved;"))
    for machine in machines:
        assert run(machine, status=1) == b""
    run(js, status=1, error="Amber application returned false")
    assert browser_status(browser) == b"0"

    build("""module checked layer app;
fn main() -> Bool effects {} requires -7 % 3 == 2; { return true; }
""")
    for machine in machines:
        no_input(machine)
    assert run(js) == b""
    assert browser_status(browser) == b"1"

print("AOT status commands preserved exit codes, entry contracts, storage and fault replay")
