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
magic = bytes.fromhex("28b52ffd")


def invoke(host, *arguments, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=360)
    assert result.returncode == 0, (command, result.returncode, result.stdout[:300], result.stderr[:300])
    return json.loads(result.stdout) if result.stdout else None


def wire(raw):
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": raw.hex()}


def tag(name, *values):
    return {"tag": name, "values": list(values)} if values else name


def call(host, function, data, *numbers):
    request = json.dumps({"function": "zstd." + function, "args": [wire(data), *numbers]}).encode()
    return invoke(host, request=request)


def reference(operation, data):
    code = (
        'const zlib = require("node:zlib"); '
        'const data = require("node:fs").readFileSync(0); '
        'process.stdout.write(zlib[process.argv[1]](data));'
    )
    return subprocess.run([node, "-e", code, operation], input=data, capture_output=True,
                          env=environment, check=True, timeout=30).stdout


def block(kind, size, payload=b"", last=True):
    return ((size << 3) | (kind << 1) | int(last)).to_bytes(3, "little") + payload


def single(size, blocks, flags=0):
    return magic + bytes((0x20 | flags, size)) + blocks


with tempfile.TemporaryDirectory(prefix="stdlib-zstd-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["zstd"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8"
    )
    (project / "probe.amber").write_text("""module probe layer app;
fn pack(value: String) -> String effects {}
  requires text.length(value) < 18446744073709551616;
{
  return zstd.compress(value);
}
""", encoding="utf-8")
    certificate = work / "zstd.proof"
    obligations = invoke(native, "certify", project, certificate)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, certificate)["certified"] == obligations

    exe = work / ("codec.exe" if windows else "codec")
    p3 = work / "codec.component.wasm"
    browser = work / "codec.wasm"
    invoke(native, "build", project, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(p3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    letters = b"zstd reference compressed sequences " * 256
    compressed = reference("zstdCompressSync", letters)
    rle = single(4, block(1, 4, b"\xff"))
    no_content_size = magic + b"\0\0" + block(0, 3, b"abc")
    many_blocks = single(1, block(0, 0, last=False) * 4096 + block(1, 1, b"z"))
    mixed_blocks = single(5, block(0, 3, b"abc", last=False) + block(1, 2, b"z"))
    assert reference("zstdDecompressSync", many_blocks) == b"z"
    assert reference("zstdDecompressSync", mixed_blocks) == b"abczz"
    for host in hosts:
        for data in (
            b"", b"z", b"\0\xff\x80", bytes(range(255)), bytes(range(256)),
            (b"xy" * 32895) + b"x", b"\xff" * 65792, b"ab" * 65536 + b"\x80",
        ):
            wire_frame = call(host, "compress", data)
            frame = bytes.fromhex(wire_frame["bytes"])
            assert reference("zstdDecompressSync", frame) == data
            assert call(host, "decompress_basic", frame, len(data)) == tag("Ok", wire(data))
        assert call(host, "compress", b"\xff" * 4) == wire(rle)
        assert call(host, "decompress_basic", many_blocks, 1) == tag("Ok", "z")
        assert call(host, "decompress_basic", mixed_blocks, 5) == tag("Ok", "abczz")
        assert call(host, "decompress_basic", mixed_blocks, 4) == tag("Err", "OutputLimit")
        assert call(host, "decompress_basic", no_content_size, 3) == tag("Ok", "abc")
        assert call(host, "decompress_basic", rle, 3) == tag("Err", "OutputLimit")
        assert call(host, "decompress_basic", compressed, len(letters)) == tag("Err", "Unsupported")
        assert call(host, "decompress_basic", single(0, block(0, 0) + bytes(4), 4), 0) == tag("Err", "Unsupported")
        assert call(host, "decompress_basic", magic + b"\x21\x01\x00" + block(0, 0), 0) == tag("Err", "Unsupported")
        for malformed in (
            b"", rle[:-1], rle + b"\0", single(5, block(1, 4, b"a")), single(3, block(1, 4, b"a")),
            single(4, block(3, 4, b"abcd")), single(1, block(0, 1, b"a", last=False)),
            single(0, block(0, 0), 8), single(0, block(0, 131073)), single(2, block(0, 3, b"abc")),
            single(0, block(2, 1, b"a")),
        ):
            assert call(host, "decompress_basic", malformed, 1024) == tag("Err", "Malformed"), malformed.hex()
        header = call(host, "frame_header", compressed, 0)
        assert header["tag"] == "Some" and header["values"][0]["tag"] == "Standard"
        start, _, size, dictionary, _ = header["values"][0]["values"]
        assert size == tag("Some", len(letters)) and dictionary == 0
        assert call(host, "block_header", compressed, start)["values"][0]["tag"] == "Compressed"
        assert call(host, "block_header", b"x" + block(2, 1, b"c"), 1) == tag("Some", tag("Compressed", True, 4, 5))
        assert call(host, "block_header", block(1, 131072, b"z"), 0) == tag("Some", tag("Repeat", True, 3, 4, 131072))
        assert call(host, "block_header", block(0, 0, last=False), 0) == tag("Some", tag("Raw", False, 3, 3))
        assert call(host, "block_header", block(0, 1), 0) == "None"
        assert call(host, "block_header", block(3, 0), 0) == "None"
        assert call(host, "block_header", block(1, 131073, b"x"), 0) == "None"
        assert call(host, "frame_header", single(0, b"", 8), 0) == "None"
        assert call(host, "frame_header", single(0, b"", 16), 0) == tag("Some", tag("Standard", 6, 0, tag("Some", 0), 0, False))
        assert call(host, "frame_header", magic + b"\x25\xff\x01", 0) == tag("Some", tag("Standard", 7, 1, tag("Some", 1), 255, True))
        assert call(host, "frame_header", no_content_size, -1) == "None"
        assert call(host, "frame_header", no_content_size, 0) == tag("Some", tag("Standard", 6, 1024, "None", 0, False))
        for code in (0x50, 0x5F):
            skippable = bytes((code, 0x2A, 0x4D, 0x18, 1, 0, 0, 0, 0xFF))
            assert call(host, "frame_header", skippable[:-1], 0) == "None"
            assert call(host, "frame_header", b"x" + skippable, 1) == tag("Some", tag("Skippable", 10))
        for descriptor, size, width, stored in (
            (0x20, 255, 1, 255), (0x60, 65791, 2, 65535),
            (0xA0, 1 << 31, 4, 1 << 31), (0xE0, (1 << 64) - 1, 8, (1 << 64) - 1),
        ):
            header = magic + bytes((descriptor,)) + stored.to_bytes(width, "little")
            assert call(host, "frame_header", header[:-1], 0) == "None"
            assert call(host, "frame_header", header, 0) == tag("Some", tag("Standard", 5 + width, size, tag("Some", size), 0, False))

print(f"Zstandard raw and RLE frames agree with libzstd on native, Preview 3 and browser AOT ({obligations} audited obligations)")
