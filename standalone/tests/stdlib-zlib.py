import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile
import zlib


amber, wasmtime, component = (str(Path(value).resolve()) for value in sys.argv[1:])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None):
    process = subprocess.run(
        [*host, *map(str, arguments)], input=request, env=environment, capture_output=True, timeout=360
    )
    assert process.returncode == 0, (host, arguments, process.stderr, process.stdout[:300])
    return process.stdout


def call(host, name, data, *extra):
    request = json.dumps({"function": f"example.{name}", "args": [{"bytes": data.hex()}, *extra]})
    return json.loads(invoke(host, request=request.encode()))


def binary(value):
    return value.encode() if isinstance(value, str) else bytes.fromhex(value["bytes"])


def refused(name):
    return {"tag": "Err", "values": [name]}


def exercise(host):
    stored = random.Random(3101).randbytes(65_537)
    repeated = (b"scanline\0" * 1000 + b"tail") * 6
    for clear, external in [
        (b"", zlib.compress(b"")),
        (b"\0\xff\x80", zlib.compress(b"\0\xff\x80")),
        (stored, zlib.compress(stored, level=0)),
        (repeated, zlib.compress(repeated, level=7)),
    ]:
        encoded = binary(call(host, "compress", clear))
        assert zlib.decompress(encoded) == clear
        decoded = call(host, "decompress", external, len(clear))
        assert decoded["tag"] == "Ok" and binary(decoded["values"][0]) == clear, decoded
        if clear:
            assert call(host, "decompress", external, len(clear) - 1) == refused("OutputLimit")

    framed = zlib.compress(b"one stream only")
    broken = framed[:-1] + bytes([framed[-1] ^ 1])
    assert call(host, "decompress", broken, 200) == refused("ChecksumMismatch")
    for malformed in (framed + b"\0", framed[:-1], framed[:4], b"\xff" + framed[1:]):
        assert call(host, "decompress", malformed, 200) == refused("Malformed")
    dictionary = zlib.compressobj(zdict=b"known read-only dictionary")
    framed = dictionary.compress(b"read-only") + dictionary.flush()
    assert call(host, "decompress", framed, 200) == refused("Dictionary")


with tempfile.TemporaryDirectory(prefix="stdlib-zlib-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["zlib"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "example.amber").write_text("""module example layer app;
fn compress(value: String) -> String effects {} { return zlib.compress(value); }
fn decompress(value: String, limit: Int) -> Result<String, zlib.Error> effects {}
  requires limit >= 0;
{
  return zlib.decompress(value, limit);
}
""")
    machine = work / ("codec.exe" if windows else "codec")
    guest = work / "codec.wasm"
    cache = work / "proof-cache"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", machine)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", guest)
    exercise([str(machine)])
    exercise([wasmtime, "run", "--dir", ".", str(guest)])

print("Amber zlib streams interoperate with Python on native and WASI Preview 3")
