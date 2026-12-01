import base64
import json
import math
import os
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile
import zlib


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


def decode_amber(host, image, limit):
    args = [{"bytes": image.hex()}, limit]
    request = json.dumps({"function": "picture.decode", "args": args}).encode()
    return json.loads(invoke(host, request=request))


def octets(wire):
    return bytes.fromhex(wire["bytes"]) if isinstance(wire, dict) else wire.encode()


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
    for host in hosts:
        image = encode(host, width, height, 3, gradient, 85)
        result = decode_amber(host, image, width * height)
        assert result["tag"] == "Ok"
        *dimensions, wire = result["values"][0]["values"]
        assert dimensions == [width, height, 3]
        _, expected, _ = decode(image)
        actual = octets(wire)
        assert len(actual) == len(expected) and max(abs(a - b) for a, b in zip(actual, expected)) <= 4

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


# ImageMagick produced these fixtures with independent Huffman and quantization tables.
# The color files use one MCU per restart interval.
external_samples = [
    ('gray', (15, 11, 1),
     "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAUDBAQEAwUEBAQFBQUGBwwIBwcHBw8LCwkMEQ8SEhEP"
     "ERETFhwXExQaFRERGCEYGh0dHx8fExciJCIeJBweHx7/wAALCAALAA8BAREA/8QAFgABAQEAAAAA"
     "AAAAAAAAAAAAAAYI/8QAHBAAAQMFAAAAAAAAAAAAAAAAAAMFFRdUZJGi/9oACAEBAAA/AL2uuZ0K"
     "65nRgWadL1XYmnS9V2f/2Q==",
     "eNr7/x8FPEcFZ1DBFlQwExU0oIJUVOCLCkxQgQQqYEYFAGDzUoE=",
    ),
    ('rgb444', (31, 21, 3),
     "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAMCAgICAgMCAgIDAwMDBAYEBAQEBAgGBgUGCQgKCgkI"
     "CQkKDA8MCgsOCwkJDRENDg8QEBEQCgwSExIQEw8QEBD/2wBDAQMDAwQDBAgEBAgQCwkLEBAQEBAQ"
     "EBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBD/wAARCAAVAB8DAREA"
     "AhEBAxEB/8QAFgAAAwAAAAAAAAAAAAAAAAAABgcI/8QAGxAAAgEFAAAAAAAAAAAAAAAAABahAQRR"
     "U2P/xAAWAQADAAAAAAAAAAAAAAAAAAAEBQb/xAAZEQEBAAMBAAAAAAAAAAAAAAAAFAECE2H/3QAE"
     "AAH/2gAMAwEAAhEDEQA/AJKQ+MDKkFP4/9CSkPjAypBT+P/RkpD4wMqQU/j/0pKQ+MDKkFP4/9MY"
     "Q6aYAKjGZ//UGEOmmACoxmf/1RhDppgAqMZn/9YYQ6aYAKjGZ//XbS1YYgk+uyr5Yf/QbS1YYgk+"
     "uyr5Yf/RbS1YYgk+uyr5Yf/SbS1YYgk+uyr5Yf/Z",
     "eNoT17AQpxlS1LOnHdIydqIdMrJypx2ydPKmHXJw96Ud8vINoh0KDgqnHYqNjKIdSkmIpx3KS0um"
     "HSrNSaUdqi/KpB3qqMimHZpQV0A7NL2llHZoYVcF7dCqibW0Q5tmNNIO7ZrXRjt0aEkX7RAAjrsQ"
     "gQ==",
    ),
    ('rgb422', (31, 21, 3),
     "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAMCAgICAgMCAgIDAwMDBAYEBAQEBAgGBgUGCQgKCgkI"
     "CQkKDA8MCgsOCwkJDRENDg8QEBEQCgwSExIQEw8QEBD/2wBDAQMDAwQDBAgEBAgQCwkLEBAQEBAQ"
     "EBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBD/wAARCAAVAB8DASEA"
     "AhEBAxEB/8QAFwABAAMAAAAAAAAAAAAAAAAAAAYHCP/EABsQAAIBBQAAAAAAAAAAAAAAAAAWoQEE"
     "UVNj/8QAFgEAAwAAAAAAAAAAAAAAAAAABAUG/8QAGREBAQADAQAAAAAAAAAAAAAAABQBAhNh/90A"
     "BAAB/9oADAMBAAIRAxEAPwDJSHxgIfGBlSCn8f/QyUh8YCHxgZUgp/H/0Ywh00wEOmmACoxmf//S"
     "jCHTTAQ6aYAKjGZ//9O2lqwxAWrDEEn12VfLD//UtpasMQFqwxBJ9dlXyw//2Q==",
     "eNoT17AQpxlS1LOnHdIydqIdMrJypx2ydPKmHXJw96Ud8vINoh0KDgqnHYqNjKIdSkmIpx3KS0um"
     "HSrNSaUdqi/KpB3qqMimHZpQV0A7NL2llHZoYVcF7dCqibW0Q5tmNNIO7ZrXRjt0aEkX7RAAjrsQ"
     "gQ==",
    ),
    ('rgb420', (31, 21, 3),
     "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAMCAgICAgMCAgIDAwMDBAYEBAQEBAgGBgUGCQgKCgkI"
     "CQkKDA8MCgsOCwkJDRENDg8QEBEQCgwSExIQEw8QEBD/2wBDAQMDAwQDBAgEBAgQCwkLEBAQEBAQ"
     "EBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBD/wAARCAAVAB8DASIA"
     "AhEBAxEB/8QAFgABAQEAAAAAAAAAAAAAAAAAAAgH/8QAGxAAAgEFAAAAAAAAAAAAAAAAABahAQRR"
     "U2P/xAAVAQEBAAAAAAAAAAAAAAAAAAACBv/EABkRAAEFAAAAAAAAAAAAAAAAAAACEhVRYf/dAAQA"
     "Af/aAAwDAQACEQMRAD8AkpD4wEPjBRyHTTAQ6aYFJ6KOw//QkpD4wEPjBRyHTTAQ6aYFJ6KOw//R"
     "1pasMQFqwxABIvVZXMTR/9LWlqwxAWrDEAEi9VlcxNH/2Q==",
     "eNqTULeSoBlS1LOnHdIwcaEdMrJypx2ycvSmHXJ286Ud8vENoh0KCQoPDg6lERkbERMdGUUjMjU+"
     "PiUhnkZkXlpKTnoKjcjSnHTaofqiLNqhjvJc2qEJdUW0QzObS6e3lNKIXNhVtaC7ikbkqom1tEOb"
     "pjfRDu2Z27FrXhuNyMOLew4t6aIRCQCU+BK1",
    ),
]


def exercise_external(hosts):
    for name, shape, jpeg, samples in external_samples:
        image = base64.b64decode(jpeg)
        expected = zlib.decompress(base64.b64decode(samples))
        limit = shape[0] * shape[1]
        answers = [decode_amber(host, image, limit) for host in hosts]
        assert answers[0] == answers[1] and answers[0]["tag"] == "Ok", (name, answers)
        tile = answers[0]["values"][0]
        *dimensions, wire = tile["values"]
        actual = octets(wire)
        assert tile["tag"] == "Pixels" and dimensions == list(shape) and len(actual) == len(expected)
        error = [abs(a - b) for a, b in zip(actual, expected)]
        assert max(error) <= 12 and sum(error) / len(error) <= 4, (name, max(error))
        for host in hosts:
            assert decode_amber(host, image, limit - 1) == {"tag": "Err", "values": ["OutputLimit"]}
            assert decode_amber(host, image[:-2], limit) == {"tag": "Err", "values": ["Malformed"]}
            if b"\xff\xd0" in image:
                changed = image.replace(b"\xff\xd0", b"\xff\xd2", 1)
                assert decode_amber(host, changed, limit) == {"tag": "Err", "values": ["Malformed"]}
    progressive = image.replace(b"\xff\xc0", b"\xff\xc2", 1)
    for host in hosts:
        assert decode_amber(host, progressive, limit) == {"tag": "Err", "values": ["Unsupported"]}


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
fn decode(value: String, limit: Int) -> Result<jpeg.Image, jpeg.DecodeError> effects {}
  requires limit >= 0;
{
  return jpeg.decode(value, limit);
}
""")
    machine = work / ("jpeg.exe" if windows else "jpeg")
    guest = work / "jpeg.wasm"
    cache = work / "proof-cache"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", machine)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", guest)
    hosts = ([str(machine)], [wasmtime, "run", "--dir", ".", str(guest)])
    exercise(hosts)
    exercise_external(hosts)

print("Native and Preview 3 agree on baseline JPEG encoding, external decoding and restart markers")
