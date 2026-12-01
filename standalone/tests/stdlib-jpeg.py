import json
import math
import os
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(arg).resolve()) for arg in sys.argv[1:])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None):
    command = [*host, *map(str, arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=180)
    assert result.returncode == 0, (command, result.returncode, result.stderr, result.stdout[:300])
    return result.stdout


def call(host, name, width, height, components, pixels, *quality):
    args = [width, height, components, {"bytes": pixels.hex()}, *quality]
    request = json.dumps({"function": f"picture.{name}", "args": args}).encode()
    return json.loads(invoke(host, request=request))


def encode(host, width, height, components, pixels, quality=None):
    if quality is None:
        reply = call(host, "encode", width, height, components, pixels)
    else:
        reply = call(host, "encode_quality", width, height, components, pixels, quality)
    assert reply["tag"] == "Ok", reply
    return bytes.fromhex(reply["values"][0]["bytes"])


def read_huffman(payload, tables):
    while payload:
        selector, counts = payload[0], payload[1:17]
        symbols = payload[17:17 + sum(counts)]
        assert len(counts) == 16 and len(symbols) == sum(counts)
        lookup = {}
        code, position = 0, 0
        for width, count in enumerate(counts, 1):
            for value in symbols[position:position + count]:
                assert code < (1 << width) - 1
                lookup[width, code] = value
                code += 1
            code <<= 1
            position += count
        assert selector not in tables
        tables[selector] = lookup
        payload = payload[17 + len(symbols):]


class Entropy:
    def __init__(self, raw):
        assert raw.endswith(b"\xff\xd9")
        encoded = raw[:-2]
        self.data = encoded.replace(b"\xff\x00", b"\xff")
        assert encoded == self.data.replace(b"\xff", b"\xff\x00")
        self.stuffed = b"\xff\x00" in encoded
        self.position = 0

    def take(self, count):
        value = 0
        for _ in range(count):
            byte, bit = divmod(self.position, 8)
            value = (value << 1) | ((self.data[byte] >> (7 - bit)) & 1)
            self.position += 1
        return value

    def symbol(self, table):
        code = 0
        for width in range(1, 17):
            code = (code << 1) | self.take(1)
            if (width, code) in table:
                return table[width, code]
        raise AssertionError("invalid Huffman code")

    def amplitude(self, width):
        value = self.take(width)
        return value if width == 0 or value >= 1 << (width - 1) else value + 1 - (1 << width)

    def finish(self):
        rest = 8 * len(self.data) - self.position
        assert 0 <= rest < 8 and self.take(rest) == (1 << rest) - 1


# The test uses the standard floating point inverse transform to check the
# pixels recovered from the bitstream. The Amber encoder uses fixed point DCT.
order = [
    (u, diagonal - u)
    for diagonal in range(15)
    for u in sorted(range(max(0, diagonal - 7), min(7, diagonal) + 1), reverse=diagonal % 2 == 1)
]
basis = [
    [math.cos((2 * position + 1) * frequency * math.pi / 16) * (0.5 if frequency else math.sqrt(0.125))
     for frequency in range(8)]
    for position in range(8)
]


def sample(value):
    return min(255, max(0, round(value)))


def block(bits, quant, dc, ac, previous):
    category = bits.symbol(dc)
    assert category <= 11
    predictor = previous + bits.amplitude(category)
    values = [(0, 0, predictor * quant[0])]
    column = 1
    while column < 64:
        code = bits.symbol(ac)
        if code == 0:
            break
        if code == 0xF0:
            column += 16
            assert column <= 64
            continue
        zeroes, category = divmod(code, 16)
        column += zeroes
        assert column < 64 and 1 <= category <= 10
        u, v = order[column]
        values.append((u, v, bits.amplitude(category) * quant[column]))
        column += 1
    pixels = [
        sample(128 + sum(value * basis[x][u] * basis[y][v] for u, v, value in values))
        for y in range(8)
        for x in range(8)
    ]
    return predictor, pixels


def decode(encoded):
    assert encoded[:2] == b"\xff\xd8" and encoded[2:4] == b"\xff\xe0"
    huffman, quantization, components, selectors = {}, {}, {}, []
    offset, width, height = 2, None, None
    while not selectors:
        marker, size = struct.unpack_from(">HH", encoded, offset)
        assert size >= 2 and offset + 2 + size <= len(encoded)
        data = encoded[offset + 4:offset + 2 + size]
        offset += 2 + size
        if marker == 0xFFE0:
            assert data.startswith(b"JFIF\0")
        elif marker == 0xFFDB:
            assert len(data) % 65 == 0
            for position in range(0, len(data), 65):
                table, quant = data[position], data[position + 1:position + 65]
                assert table < 4 and 0 not in quant
                quantization[table] = quant
        elif marker == 0xFFC4:
            read_huffman(data, huffman)
        elif marker == 0xFFC0:
            precision, height, width, count = struct.unpack_from(">BHHB", data)
            assert precision == 8 and count in (1, 3) and len(data) == 6 + 3 * count
            for position in range(6, len(data), 3):
                number, sampling, quant = data[position:position + 3]
                assert sampling == 0x11 and number not in components
                components[number] = quant
        elif marker == 0xFFDA:
            assert width and height and data[0] == len(components)
            assert data[-3:] == b"\x00\x3f\x00" and len(data) == 4 + 2 * data[0]
            for position in range(1, len(data) - 3, 2):
                number, lookup = data[position:position + 2]
                selectors.append((number, quantization[components[number]], huffman[lookup >> 4],
                                  huffman[0x10 + (lookup & 15)]))
        else:
            raise AssertionError(f"unexpected JPEG marker {marker:#06x}")

    bits = Entropy(encoded[offset:])
    channels = len(selectors)
    previous = {number: 0 for number in components}
    output = bytearray(width * height * channels)
    for row in range(0, height, 8):
        for col in range(0, width, 8):
            planes = []
            for number, table, dc, ac in selectors:
                previous[number], values = block(bits, table, dc, ac, previous[number])
                planes.append(values)
            for y in range(min(8, height - row)):
                for x in range(min(8, width - col)):
                    Y, *chroma = (plane[8 * y + x] for plane in planes)
                    position = ((row + y) * width + col + x) * channels
                    if chroma:
                        cb, cr = (value - 128 for value in chroma)
                        output[position:position + 3] = bytes((
                            sample(Y + 1.402 * cr),
                            sample(Y - 0.34414 * cb - 0.71414 * cr),
                            sample(Y + 1.772 * cb),
                        ))
                    else:
                        output[position] = Y
    bits.finish()
    return (width, height, channels), output, bits.stuffed


def exercise(hosts):
    sample_cases = [
        (1, 1, 3, b"\xf7\x0b\x28"),
        (9, 13, 1, bytes([173]) * 9 * 13),
        (17, 9, 3, bytes([38, 177, 209]) * 17 * 9),
    ]
    for width, height, channels, pixels in sample_cases:
        images = [encode(host, width, height, channels, pixels) for host in hosts]
        assert images[0] == images[1]
        size, decoded, _ = decode(images[0])
        assert size == (width, height, channels)
        assert max(abs(a - b) for a, b in zip(decoded, pixels)) <= 4

    width, height = 19, 13
    gradient = bytes(channel for y in range(height) for x in range(width)
                     for channel in (13 + 9 * x + 2 * y, 31 + 7 * y + 5 * x, 41 + 4 * x + 6 * y))
    errors = []
    for quality in (30, 85, 100):
        images = [encode(host, width, height, 3, gradient, quality) for host in hosts]
        assert images[0] == images[1]
        size, pixels, _ = decode(images[0])
        assert size == (width, height, 3)
        errors.append(sum(abs(a - b) for a, b in zip(pixels, gradient)) / len(gradient))
    assert errors[2] < errors[1] < errors[0] < 8 and errors[2] < 2, errors

    noise = random.Random(8).randbytes(31 * 25)
    for host in hosts:
        encoded = encode(host, 31, 25, 1, noise, 100)
        shape, pixels, stuffed = decode(encoded)
        assert shape == (31, 25, 1) and stuffed
        assert max(abs(a - b) for a, b in zip(pixels, noise)) <= 4
        for args in [(0, 1, 1, b""), (1, 1, 4, bytes(4)), (1, 2, 3, b"ABC")]:
            assert call(host, "encode", *args) == {"tag": "Err", "values": ["InvalidImage"]}
        for quality in (0, 101):
            assert call(host, "encode_quality", 1, 1, 1, b"A", quality) == {
                "tag": "Err", "values": ["InvalidQuality"]
            }


with tempfile.TemporaryDirectory(prefix="stdlib-jpeg-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["jpeg"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "picture.amber").write_text("""module picture layer app;
fn encode(width: Int, height: Int, components: Int, pixels: String) -> Result<String, jpeg.Error> effects {} {
  return jpeg.encode(width, height, components, pixels);
}
fn encode_quality(width: Int, height: Int, components: Int, pixels: String, quality: Int) -> Result<String, jpeg.Error> effects {} {
  return jpeg.encode_quality(width, height, components, pixels, quality);
}
""")
    machine = work / ("jpeg.exe" if windows else "jpeg")
    guest = work / "jpeg.wasm"
    cache = work / "proof-cache"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", machine)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", guest)
    exercise(([str(machine)], [wasmtime, "run", "--dir", ".", str(guest)]))

print("Native and Preview 3 write identical baseline JPEG decoded by the independent reference")
