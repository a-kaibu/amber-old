import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, compiler, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
environment = {**os.environ, "PATH": ""}
source = """module entropy_example layer app;
fn draw(size: Int) -> Option<String> effects {Entropy}
  ensures match (result) {
    Some(bytes) => 0 <= size && size <= 65536 && text.length(bytes) == size,
    None => size != 0,
  };
{
  return random.bytes(size);
}

fn length(size: Int) -> Int effects {Entropy} {
  return match (draw(size)) { Some(bytes) => text.length(bytes), None => -1, };
}
"""


def invoke(command, request=None, *, error=None):
    completed = subprocess.run([str(arg) for arg in command], input=request, capture_output=True,
                               env=environment, timeout=240)
    if error:
        assert completed.returncode != 0 and error in completed.stderr, completed.stderr
        return None
    assert completed.returncode == 0, completed.stderr
    return json.loads(completed.stdout) if completed.stdout else None


def check(host, replay):
    simulated = host("length", [32], [])
    assert simulated["result"] == -1 and simulated["trace"] == [
        {"call": "sim.random_bytes", "arguments": [32], "value": "None"}
    ]
    replay.write_text(json.dumps(simulated), encoding="utf-8")
    assert host("length", [32], ["--replay", replay]) == simulated
    for size, length in ((-1, -1), (0, 0), (65537, -1), (2**80, -1)):
        assert host("length", [size], ["--system-random"])["result"] == length
    assert host("length", [65536], ["--system-random"])["result"] == 65536
    host("length", [32], ["--record-entropy"], error=b"requires --system-random")
    redacted = host("length", [32], ["--system-random"])
    assert redacted["result"] == 32 and redacted["trace"][0]["value"] == "redacted"
    replay.write_text(json.dumps(redacted), encoding="utf-8")
    host("length", [32], ["--replay", replay], error=b"E_REPLAY_ENTROPY")
    first = host("length", [32], ["--system-random", "--record-entropy"])
    again = host("length", [32], ["--system-random", "--record-entropy"])
    assert first["trace"][0]["value"] != again["trace"][0]["value"]
    replay.write_text(json.dumps(first), encoding="utf-8")
    assert host("length", [32], ["--replay", replay]) == first
    host("length", [33], ["--replay", replay], error=b"E_REPLAY_ENTROPY")
    first["trace"][0]["value"]["values"][0] = "too short"
    replay.write_text(json.dumps(first), encoding="utf-8")
    host("length", [32], ["--replay", replay], error=b"E_REPLAY_ENTROPY")


with tempfile.TemporaryDirectory(prefix="entropy-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = {"layers": {"app": {"depends_on": [], "effects": ["Entropy"]}}}
    (project / "policy.json").write_text(json.dumps(policy),
                                        encoding="utf-8")
    module = project / "entropy_example.amber"
    module.write_text(source, encoding="utf-8")
    denied = work / "denied.amber"
    denied.write_text(source.replace("module entropy_example layer app;", "module denied layer domain;")
                      .replace("effects {Entropy}", "effects {}"), encoding="utf-8")
    invoke([amber, "check", denied], error=b"E_EFFECT")
    invoke([amber, "emit-go", project, work / "legacy.go"], error=b"E_GO_EFFECT")
    certificate = work / "entropy.proof"
    proof_count = invoke([amber, "certify", project, certificate])["proved"]
    p3 = [wasmtime, "run", "--dir", ".", compiler]
    assert proof_count > 0 and invoke([*p3, "audit", project, certificate])["certified"] == proof_count
    replay = work / "replay.json"

    for cli in ([amber], p3):
        def interpret(name, args, flags, error=None):
            return invoke([*cli, "run", project, "entropy_example." + name, "--args", json.dumps(args), *flags],
                          error=error)

        check(interpret, replay)

    native = "x86_64-windows" if sys.platform == "win32" else "x86_64-linux"
    targets = ("x86_64-windows", "aarch64-windows", "x86_64-linux", "aarch64-linux",
               "aarch64-macos", "wasm32-wasip3", "wasm32-browser")
    products = work / "products"
    invoke([amber, "build", project, "--aot", "--out-dir", products,
            *(arg for target in targets for arg in ("--target", target))])
    executable = products / (native + (".exe" if sys.platform == "win32" else ""))

    def request(name, args):
        return json.dumps({"function": "entropy_example." + name, "args": args, "trace": True}).encode()

    for host in ([executable], [wasmtime, "run", "--dir", ".", products / "wasm32-wasip3.wasm"]):
        def aot(name, args, flags, error=None):
            return invoke([*host, *flags], request(name, args), error=error)

        check(aot, replay)

    browser = [node, "standalone/tests/browser-command.mjs", products / "wasm32-browser.wasm"]
    assert invoke(browser, request("length", [32]))["result"] == -1
    assert invoke(browser, request("length", [0]))["result"] == 0

print(f"Entropy capability, byte bounds, secure sources and trace replay passed ({proof_count} audited obligations)")
