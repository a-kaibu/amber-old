import gzip
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile
import zlib


def invoke(host, *arguments, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True,
                            env={**os.environ, "PATH": ""}, timeout=360)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def wire(value):
    if isinstance(value, bytes):
        try:
            return value.decode("utf-8")
        except UnicodeDecodeError:
            return {"bytes": value.hex()}
    return value


def call(host, name, *values):
    arguments = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    request = json.dumps({"function": f"probe.{name}", "args": arguments}).encode()
    return invoke(host, request=request)


def tag(name, *values):
    return {"tag": name, "values": list(values)} if values else name


def raw_deflate(value, level=6, strategy=zlib.Z_DEFAULT_STRATEGY):
    compressor = zlib.compressobj(level, zlib.DEFLATED, -15, 8, strategy)
    return compressor.compress(value) + compressor.flush()


def member(deflated, plain):
    return (bytes.fromhex("1f8b08000000000000ff") + deflated
            + zlib.crc32(plain).to_bytes(4, "little") + len(plain).to_bytes(4, "little"))


def flip(value, offset, bit=1):
    return value[:offset] + bytes([value[offset] ^ bit]) + value[offset + 1:]


def pack_fields(*fields):
    packed = 0
    offset = 0
    for value, width in fields:
        packed |= value << offset
        offset += width
    return packed.to_bytes((offset + 7) // 8, "little")


def reverse(value, width):
    return int(f"{value:0{width}b}"[::-1], 2)


def fixed_symbol(symbol):
    if symbol < 144:
        return reverse(symbol + 48, 8), 8
    if symbol < 256:
        return reverse(symbol + 256, 9), 9
    if symbol < 280:
        return reverse(symbol - 256, 7), 7
    return reverse(symbol - 88, 8), 8


def check(host):
    random_bytes = random.Random(1952).randbytes(66000)
    stored = raw_deflate(random_bytes, level=0)
    fixed_plain = b"ABCD" * 700 + bytes(range(256))
    fixed = raw_deflate(fixed_plain, strategy=zlib.Z_FIXED)
    dynamic_plain = b"cabbage carrots potatoes spinach oranges and many more vegetables" * 900
    dynamic = raw_deflate(dynamic_plain)
    assert (stored[0] >> 1 & 3, fixed[0] >> 1 & 3, dynamic[0] >> 1 & 3) == (0, 1, 2)

    # The final fixed block reaches across the stored block at the maximum DEFLATE distance.
    history = bytes(range(256)) * 128
    full_window = (b"\0" + len(history).to_bytes(2, "little")
                   + (65535 - len(history)).to_bytes(2, "little") + history)
    distant_match = pack_fields((3, 3), (reverse(1, 7), 7), (reverse(29, 5), 5), (8191, 13), (0, 7))
    distant_plain = history + history[:3]

    # Exercise every fixed literal and length symbol, including overlapping distance-1 copies.
    length_bases = (3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59,
                    67, 83, 99, 115, 131, 163, 195, 227, 258)
    fields = [(3, 3), *(fixed_symbol(code) for code in range(256))]
    coverage = bytes(range(256))
    for code, base in enumerate(length_bases, 257):
        width = (code - 261) // 4 if 265 <= code <= 284 else 0
        extra = (1 << width) - 1 - (code == 284)
        fields.extend((fixed_symbol(code), (extra, width), (0, 5)))
        coverage += b"\xff" * (base + extra)
    fixed_coverage = pack_fields(*fields, fixed_symbol(256))

    # A dynamic block whose sole literal is EOB has no distance tree or matches.
    # The code-length alphabet has codes for 0, 1, and 18.
    empty_dynamic = pack_fields((5, 3), (0, 5), (0, 5), (14, 4),
                                (0, 3), (0, 3), (2, 3), (1, 3),
                                *((0, 3),) * 13, (2, 3),
                                (reverse(3, 2), 2), (127, 7),
                                (reverse(3, 2), 2), (107, 7),
                                (reverse(2, 2), 2), (0, 1), (0, 1))

    for deflated, plain in ((stored, random_bytes), (fixed, fixed_plain), (dynamic, dynamic_plain),
                             (full_window + distant_match, distant_plain), (empty_dynamic, b""),
                             (fixed_coverage, coverage)):
        encoded = member(deflated, plain)
        assert gzip.decompress(encoded) == plain
        assert call(host, "decompress", encoded, len(plain)) == tag("Ok", wire(plain))
        if plain:
            assert call(host, "decompress", encoded, len(plain) - 1) == tag("Err", "OutputLimit")

    for plain, block_type in (
        (b"", 0),
        (b"gzip\0\xff", 0),
        (random_bytes, 0),
        (random_bytes[:20] * 2 + random_bytes[40:4096], 0),
        (bytes(range(256)) * 260, 1),
        (b"a" * 261, 1),
        (b"abc" * 88 + b"!", 1),
        (b"abc/def/" * 20000 + b"tail", 1),
        (random_bytes[:2048] + b"pattern-" * 256, 1),
    ):
        wire_frame = call(host, "compress", plain)
        encoded = wire_frame.encode() if isinstance(wire_frame, str) else bytes.fromhex(wire_frame["bytes"])
        assert (encoded[10] >> 1 & 3) == block_type
        if block_type == 1 and len(plain) >= 65535:
            assert len(encoded) < len(plain) // 16
        if block_type == 0:
            assert len(encoded) == len(plain) + 18 + 5 * max(1, (len(plain) + 65534) // 65535)
        assert gzip.decompress(encoded) == plain
        assert call(host, "decompress", encoded, len(plain)) == tag("Ok", wire(plain))

    # Exercise every optional header flag, including FHCRC over binary metadata.
    extra = b"XY\x01\x00z"
    header = (bytes.fromhex("1f8b081f0000000000ff") + len(extra).to_bytes(2, "little")
              + extra + b"amber-\xff.txt\0gzip test\0")
    crc = (zlib.crc32(header) & 65535).to_bytes(2, "little")
    first = header + crc + member(raw_deflate(b"abc"), b"abc")[10:]
    second = member(raw_deflate(b"\x00\xff"), b"\x00\xff")
    assert gzip.decompress(first + second) == b"abc\x00\xff"
    assert call(host, "decompress", first + second, 5) == tag("Ok", wire(b"abc\x00\xff"))
    assert call(host, "decompress", first + second, 4) == tag("Err", "OutputLimit")
    assert call(host, "decompress", flip(first, len(header)) + second, 5) == tag("Err", "HeaderChecksumMismatch")
    assert call(host, "decompress", first + flip(second, len(second) - 8), 5) == tag("Err", "ChecksumMismatch")
    assert call(host, "decompress", first + flip(second, len(second) - 4), 5) == tag("Err", "SizeMismatch")
    empty = member(raw_deflate(b""), b"")
    assert call(host, "decompress", empty * 96, 0) == tag("Ok", "")
    for malformed in (b"", empty[:7], first + second[:-1], second + b"\0",
                      flip(second, 3, 0x20), member(b"\x07", b""),
                      member(b"\x01\x03\x00\x00\x00abc", b"abc"), member(distant_match, history[:3])):
        assert call(host, "decompress", malformed, 256) == tag("Err", "Malformed"), malformed.hex()


amber, wasmtime, component, node = (str(Path(value).resolve()) for value in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"

with tempfile.TemporaryDirectory(prefix="stdlib-gzip-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["gzip"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8")
    (project / "probe.amber").write_text("""module probe layer app;

fn compress(data: String) -> String effects {} {
  return gzip.compress(data);
}

fn decompress(data: String, limit: Int) -> Result<String, gzip.Error> effects {}
  requires limit >= 0;
{
  return gzip.decompress(data, limit);
}
""", encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "gzip.proof"
    obligations = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations

    exe = work / ("gzip.exe" if windows else "gzip")
    p3 = work / "gzip.component.wasm"
    browser = work / "gzip.wasm"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    for host in ([str(exe.resolve())], [wasmtime, "run", str(p3.resolve())],
                 [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]):
        check(host)

print(f"gzip agrees with Python gzip and zlib on native, Preview 3 and browser AOT ({obligations} audited obligations)")
