import json
import os
from pathlib import Path
import struct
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
signature = b"\x89PNG\r\n\x1a\n"
colors = {1: 0, 2: 4, 3: 2, 4: 6}


def invoke(host, *arguments, request=None):
    process = subprocess.run(
        [*host, *map(str, arguments)], input=request, env=environment, capture_output=True, timeout=360
    )
    assert process.returncode == 0, (host, arguments, process.stderr, process.stdout[:300])
    return process.stdout


def call(host, name, *arguments):
    values = [{"bytes": arg.hex()} if isinstance(arg, bytes) else arg for arg in arguments]
    request = json.dumps({"function": f"example.{name}", "args": values}).encode()
    return json.loads(invoke(host, request=request))


def binary(value):
    return value.encode() if isinstance(value, str) else bytes.fromhex(value["bytes"])


def error(name):
    return {"tag": "Err", "values": [name]}


def chunk(tag, data=b""):
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data))


def header(width, height, step, depth=8, interlace=0):
    return chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, depth, colors[step], 0, 0, interlace))


def filtered_rows(width, height, channels, pixels):
    output = bytearray()
    stride = width * channels
    for row in range(height):
        method = row % 5
        start = row * stride
        output.append(method)
        for col in range(stride):
            left = pixels[start + col - channels] if col >= channels else 0
            up = pixels[start - stride + col] if row else 0
            corner = pixels[start - stride + col - channels] if row and col >= channels else 0
            midpoint = left + up - corner
            paeth = min((left, up, corner), key=lambda sample: abs(sample - midpoint))
            bias = (0, left, up, (left + up) // 2, paeth)[method]
            output.append((pixels[start + col] - bias) & 255)
    return bytes(output)


def read_chunks(value):
    assert value.startswith(signature)
    offset = len(signature)
    chunks = []
    while offset < len(value):
        length, tag = struct.unpack_from(">I4s", value, offset)
        payload = value[offset + 8:offset + 8 + length]
        crc, = struct.unpack_from(">I", value, offset + 8 + length)
        assert crc == zlib.crc32(tag + payload)
        chunks.append((tag, payload))
        offset += 12 + length
    assert offset == len(value)
    return chunks


def exercise(host):
    width, height = 7, 6
    for channels in range(1, 5):
        stride = width * channels
        pixels = bytes((n * 37 + (n // stride) * 23) & 255 for n in range(stride * height))
        compressed = zlib.compress(filtered_rows(width, height, channels, pixels))
        framed = signature + header(width, height, channels) + chunk(b"tEXt", b"Test\0encoding")
        framed += b"".join(chunk(b"IDAT", compressed[i:i + 9]) for i in range(0, len(compressed), 9))
        framed += chunk(b"IEND")
        decoded = call(host, "decode", framed, width * height)
        assert decoded["tag"] == "Ok" and decoded["values"][0]["tag"] == "Pixels", decoded
        fields = decoded["values"][0]["values"]
        assert fields[:3] == [width, height, channels] and binary(fields[3]) == pixels, decoded
        assert call(host, "decode", framed, width * height - 1) == error("OutputLimit")

        encoded = call(host, "encode", width, height, channels, pixels)
        assert encoded["tag"] == "Ok", encoded
        chunks = read_chunks(binary(encoded["values"][0]))
        assert [tag for tag, _ in chunks] == [b"IHDR", b"IDAT", b"IEND"]
        assert chunks[0][1] == struct.pack(">IIBBBBB", width, height, 8, colors[channels], 0, 0, 0)
        expected = b"".join(b"\0" + pixels[i:i + stride] for i in range(0, len(pixels), stride))
        assert zlib.decompress(chunks[1][1]) == expected

    prefix = signature + header(1, 1, 3)
    pixels = chunk(b"IDAT", zlib.compress(b"\0abc"))
    end = chunk(b"IEND")
    assert call(host, "encode", 0, 1, 3, b"") == error("Malformed")
    assert call(host, "encode", 1, 1, 3, b"ab") == error("Malformed")
    for framed, expected in [
        (prefix + pixels, "Malformed"),
        (prefix + pixels + end + b"\0", "Malformed"),
        (prefix + pixels[:-1] + bytes([pixels[-1] ^ 1]) + end, "ChecksumMismatch"),
        (prefix + chunk(b"IDAT", zlib.compress(b"\x05abc")) + end, "Malformed"),
        (prefix + chunk(b"IDAT", zlib.compress(b"\0abcd")) + end, "Malformed"),
        (prefix + pixels + chunk(b"tEXt", b"Test\0break") + chunk(b"IDAT") + end, "Malformed"),
        (prefix + chunk(b"PLTE", b"abc") * 2 + pixels + end, "Malformed"),
        (prefix + chunk(b"tRNS", b"\0a\0b\0c") + pixels + end, "Unsupported"),
        (prefix + chunk(b"ABCD") + pixels + end, "Unsupported"),
        (signature + header(1, 1, 3, depth=16) + pixels + end, "Unsupported"),
        (signature + header(1, 1, 3, interlace=1) + pixels + end, "Unsupported"),
    ]:
        assert call(host, "decode", framed, 1) == error(expected), (framed.hex(), expected)


with tempfile.TemporaryDirectory(prefix="stdlib-png-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["png"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "example.amber").write_text("""module example layer app;
fn encode(width: Int, height: Int, channels: Int, pixels: String) -> Result<String, png.Error> effects {} {
  return png.encode(width, height, channels, pixels);
}
fn decode(value: String, limit: Int) -> Result<png.Image, png.Error> effects {}
  requires limit >= 0;
{
  return png.decode(value, limit);
}
""")
    machine = work / ("png.exe" if windows else "png")
    guest = work / "png.wasm"
    cache = work / "proof-cache"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", machine)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", guest)
    exercise([str(machine)])
    exercise([wasmtime, "run", "--dir", ".", str(guest)])

print("Amber PNG accepts external filters and writes interoperable native and Preview 3 images")
