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


def ihdr(width, height, kind, depth=8, interlace=0):
    return chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, depth, kind, 0, 0, interlace))


def header(width, height, step, depth=8, interlace=0):
    return ihdr(width, height, colors[step], depth, interlace)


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


def pack_rows(rows, depth):
    packed = bytearray()
    fields_per_byte = 8 // depth
    for row in rows:
        for start in range(0, len(row), fields_per_byte):
            fields = row[start:start + fields_per_byte]
            # Nonzero padding catches decoders that treat padding as another pixel.
            octet = (1 << (8 - len(fields) * depth)) - 1
            for index, field in enumerate(fields):
                octet |= field << (8 - (index + 1) * depth)
            packed.append(octet)
    return bytes(packed)


def decoded_pixels(host, image, width, height, channels):
    decoded = call(host, "decode", image, width * height)
    assert decoded["tag"] == "Ok", decoded
    pixels, = decoded["values"]
    assert pixels["tag"] == "Pixels" and pixels["values"][:3] == [width, height, channels], pixels
    return binary(pixels["values"][3])


def color_tests(host):
    width, height = 9, 6
    end = chunk(b"IEND")
    for depth in (1, 2, 4, 8):
        count = 1 << depth
        rows = [[(x * 37 + y * 91 - 1) % count for x in range(width)] for y in range(height)]
        packed = pack_rows(rows, depth)
        compressed = zlib.compress(filtered_rows(len(packed) // height, height, 1, packed))
        idat = chunk(b"IDAT", compressed[:5]) + chunk(b"IDAT", compressed[5:])
        table = [bytes((i, (i * 113) & 255, (37 - i) & 255)) for i in range(count)]
        alpha = bytes((i * 71) & 255 for i in range(count // 2))
        prefix = signature + ihdr(width, height, 3, depth) + chunk(b"PLTE", b"".join(table))
        flat = [index for row in rows for index in row]
        assert decoded_pixels(host, prefix + idat + end, width, height, 3) == b"".join(table[i] for i in flat)
        expected = b"".join(table[i] + bytes([alpha[i] if i < len(alpha) else 255]) for i in flat)
        image = prefix + chunk(b"tRNS", alpha) + idat + end
        assert decoded_pixels(host, image, width, height, 4) == expected
        assert call(host, "decode", image, width * height - 1) == error("OutputLimit")

        gray_prefix = signature + ihdr(width, height, 0, depth)
        gray = bytes(i * 255 // (count - 1) for i in flat)
        assert decoded_pixels(host, gray_prefix + idat + end, width, height, 1) == gray
        key = count - 1
        gray_alpha = b"".join(bytes([scaled, 0 if value == key else 255]) for value, scaled in zip(flat, gray))
        # tRNS sample precision is the image bit depth. A decoder masks high bits.
        transparency = chunk(b"tRNS", struct.pack(">H", 0xA500 | (0xFF & ~key) | key))
        assert decoded_pixels(host, gray_prefix + transparency + idat + end, width, height, 2) == gray_alpha

    rgb = b"abcabdabc"
    rgb_pixels = chunk(b"IDAT", zlib.compress(b"\0" + rgb))
    rgb_prefix = signature + header(3, 1, 3)
    optional_palette = chunk(b"PLTE", b"abc")
    transparency = chunk(b"tRNS", b"\x54a\x32b\xFFc")
    assert decoded_pixels(host, rgb_prefix + optional_palette + transparency + rgb_pixels + end, 3, 1, 4) == (
        b"abc\0abd\xffabc\0"
    )
    assert call(host, "decode", rgb_prefix + transparency + optional_palette + rgb_pixels + end, 3) == error("Malformed")
    assert call(host, "decode", rgb_prefix + chunk(b"tRNS", b"abc") + rgb_pixels + end, 3) == error("Malformed")

    indexed = signature + ihdr(1, 1, 3, 1)
    small_table = chunk(b"PLTE", b"abc")
    stored = chunk(b"IDAT", zlib.compress(b"\0\0"))
    missing_index = chunk(b"IDAT", zlib.compress(b"\0\x80"))
    empty_alpha = chunk(b"tRNS")
    assert decoded_pixels(host, indexed + small_table + empty_alpha + stored + end, 1, 1, 4) == b"abc\xff"
    for chunks in (
        stored,
        chunk(b"tRNS", b"\0") + small_table + stored,
        small_table + empty_alpha * 2 + stored,
        small_table + chunk(b"tRNS", b"\0\xff") + stored,
        small_table + stored + chunk(b"tRNS", b"\0"),
        chunk(b"PLTE", b"abcdefghi") + stored,
        small_table + missing_index,
    ):
        assert call(host, "decode", indexed + chunks + end, 1) == error("Malformed")
    for kind in (4, 6):
        prefix = signature + ihdr(1, 1, kind)
        assert call(host, "decode", prefix + empty_alpha + stored + end, 1) == error("Malformed")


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
        (prefix + chunk(b"ABCD") + pixels + end, "Unsupported"),
        (signature + header(1, 1, 3, depth=16) + pixels + end, "Unsupported"),
        (signature + header(1, 1, 3, interlace=1) + pixels + end, "Unsupported"),
    ]:
        assert call(host, "decode", framed, 1) == error(expected), (framed.hex(), expected)
    color_tests(host)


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
    invoke(wasi, "build", project.as_posix(), "--cache", cache.as_posix(),
           "--aot", "--target", "wasm32-wasip3", "-o", guest.as_posix())
    exercise([str(machine)])
    exercise([wasmtime, "run", "--dir", ".", str(guest)])

print("Amber PNG handles external filters, packed samples and transparency on native and Preview 3")
