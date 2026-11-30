import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile
import zlib


amber, wasmtime, component, node = (str(Path(value).resolve()) for value in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=120)
    if error is not None:
        assert result.returncode == 1 and error.encode() in result.stderr, (command, result.stdout, result.stderr)
        return None
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *args, error=None):
    wire = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in args]
    request = json.dumps({"function": "probe." + name, "args": wire}).encode()
    return invoke(host, request=request, error=error)


source = """module probe layer app;
fn crc(value: String) -> Index<4294967296> effects {} {
  return checksum.crc32(value);
}
fn crc_update(previous: Index<4294967296>, value: String) -> Index<4294967296> effects {} {
  return checksum.crc32_update(previous, value);
}
fn adler(value: String) -> checksum.AdlerState effects {} {
  return checksum.adler32(value);
}
fn adler_update(previous: checksum.AdlerState, value: String) -> checksum.AdlerState effects {} {
  return checksum.adler32_update(previous, value);
}
fn crc_split(value: String, split: Int) -> Index<4294967296> effects {}
  requires 0 <= split && split <= text.length(value);
{
  let previous = checksum.crc32(text.slice(value, 0, split));
  return checksum.crc32_update(previous, text.slice(value, split, text.length(value)));
}
fn adler_split(value: String, split: Int) -> checksum.AdlerState effects {}
  requires 0 <= split && split <= text.length(value);
{
  let previous = checksum.adler32(text.slice(value, 0, split));
  return checksum.adler32_update(previous, text.slice(value, split, text.length(value)));
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-checksum-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["checksum"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8"
    )
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "checksum.proof.json"
    obligations = invoke(native, "certify", project, proof)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations

    exe = work / ("checksum.exe" if windows else "checksum")
    p3 = work / "checksum.component.wasm"
    browser = work / "checksum.wasm"
    invoke(native, "build", project, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(p3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    # Construct a stream that reaches every table entry in order in the reference CRC.
    coverage = bytearray()
    previous = 0
    for index in range(256):
        next_byte = bytes([((previous ^ 0xFFFFFFFF) & 255) ^ index])
        coverage.extend(next_byte)
        previous = zlib.crc32(next_byte, previous)

    binary = random.Random(1952).randbytes(4096)
    for host in hosts:
        assert call(host, "crc", b"123456789") == 0xCBF43926
        assert call(host, "adler", b"123456789") == 0x091E01DE
        for data in (b"", b"\xff\x00\x80", bytes(range(256)), bytes(coverage), binary):
            assert call(host, "crc", data) == zlib.crc32(data)
            assert call(host, "adler", data) == zlib.adler32(data)
        assert call(host, "crc", "雪😀") == zlib.crc32("雪😀".encode())
        assert call(host, "adler", "雪😀") == zlib.adler32("雪😀".encode())
        for split in (0, 1, 7, 127, 255, 256):
            data = bytes(coverage)
            assert call(host, "crc_split", data, split) == zlib.crc32(data)
            assert call(host, "adler_split", data, split) == zlib.adler32(data)
        assert call(host, "crc_split", binary, 3177) == zlib.crc32(binary)
        assert call(host, "adler_split", binary, 3177) == zlib.adler32(binary)
        for data in (b"", b"\xff\xff\x00"):
            assert call(host, "crc_update", 0xFFFFFFFF, data) == zlib.crc32(data, 0xFFFFFFFF)
            canonical_adler = 65536 * 65520 + 65520
            assert call(host, "adler_update", canonical_adler, data) == zlib.adler32(data, canonical_adler)
        call(host, "crc_update", 1 << 32, b"", error="E_PRECONDITION")
        call(host, "adler_update", 65521, b"", error="E_PRECONDITION")
        call(host, "adler_update", 65536 * 65521 + 1, b"", error="E_PRECONDITION")
        call(host, "crc_split", b"abc", 4, error="E_PRECONDITION")

print(f"CRC-32 and Adler-32 agree with zlib on native, Preview 3 and browser AOT ({obligations} audited obligations)")
