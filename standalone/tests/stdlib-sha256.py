import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile


def invoke(host, *arguments, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True,
                            env={**os.environ, "PATH": ""}, timeout=180)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def digest(host, name, *pieces):
    request = json.dumps({"function": f"probe.{name}",
                          "args": [{"bytes": piece.hex()} for piece in pieces]}).encode()
    output = invoke(host, request=request)
    return output.encode() if isinstance(output, str) else bytes.fromhex(output["bytes"])


def check(host):
    rng = random.Random(32)
    cases = [(0, 0), (-1, 0), (-1, -1), (1 << 31, 1 << 31), (2**120 + 1, -2**65 + 3)]
    cases += [(rng.randrange(-(1 << 65), 1 << 65), rng.randrange(-(1 << 65), 1 << 65)) for _ in range(12)]
    mask = 2**32 - 1
    for left, right in cases:
        for name, expected in (("bit_xor", (left ^ right) & mask), ("bit_and", (left & right) & mask)):
            request = json.dumps({"function": f"probe.{name}", "args": [left, right]}).encode()
            assert invoke(host, request=request) == expected, (name, left, right)

    vectors = {
        b"": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        b"abc": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq":
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
    }
    for value, expected in vectors.items():
        assert digest(host, "digest", value).hex() == expected
    data = random.Random(1804).randbytes(8192)
    for length in (1, 55, 56, 57, 63, 64, 65, 119, 120, 121, 255, 4096, len(data)):
        value = data[:length]
        assert digest(host, "digest", value) == hashlib.sha256(value).digest(), length
    for cuts, length in (
        ((0, 1, 2), 3),
        ((0, 0, 0), 0),
        ((55, 56, 63), 64),
        ((63, 64, 65), 120),
        ((64, 128, 128), 1024),
        ((7, 256, 4095), 8192),
    ):
        first, second, third = cuts
        value = data[:length]
        chunks = (value[:first], value[first:second], value[second:third], value[third:])
        assert digest(host, "chunks", *chunks) == hashlib.sha256(value).digest(), (cuts, length)


source = """module probe layer app;

fn bit_xor(left: Int, right: Int) -> Index<4294967296> effects {} {
  return word32.bit_xor(left, right);
}

fn bit_and(left: Int, right: Int) -> Index<4294967296> effects {} {
  return word32.bit_and(left, right);
}

fn digest(value: String) -> String effects {}
  ensures text.length(result) == 32;
{
  return sha256.digest(value);
}

fn chunks(first: String, second: String, third: String, fourth: String) -> String effects {}
  ensures text.length(result) == 32;
{
  let a = sha256.update(sha256.init(), first);
  let b = sha256.update(a, second);
  let c = sha256.update(b, third);
  return sha256.finish(sha256.update(c, fourth));
}
"""

amber, wasmtime, component, node = (str(Path(argument).resolve()) for argument in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"

with tempfile.TemporaryDirectory(prefix="stdlib-sha256-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["sha256"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "sha256.proof"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations

    exe = work / ("sha256.exe" if windows else "sha256")
    p3 = work / "sha256.component.wasm"
    browser = work / "sha256.wasm"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    for host in ([str(exe.resolve())], [wasmtime, "run", str(p3.resolve())],
                 [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]):
        check(host)

print(f"SHA-256 matches NIST vectors and hashlib on native, Preview 3 and browser AOT ({obligations} audited obligations)")
