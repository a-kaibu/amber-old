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


def decode(encoded, luma_sampling=0x11):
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
                assert sampling == (luma_sampling if number == 1 else 0x11) and number not in components
                components[number] = (quant, sampling >> 4, sampling & 15)
        elif marker == 0xFFDA:
            assert width and height and data[0] == len(components)
            assert data[-3:] == b"\x00\x3f\x00" and len(data) == 4 + 2 * data[0]
            for position in range(1, len(data) - 3, 2):
                number, lookup = data[position:position + 2]
                quant, horizontal, vertical = components[number]
                selectors.append((number, quantization[quant], huffman[lookup >> 4],
                                  huffman[0x10 + (lookup & 15)], horizontal, vertical))
        else:
            raise AssertionError(f"unexpected JPEG marker {marker:#06x}")

    bits = Entropy(encoded[offset:])
    channels = len(selectors)
    previous = {number: 0 for number in components}
    output = bytearray(width * height * channels)
    max_h, max_v = luma_sampling >> 4, luma_sampling & 15
    for row in range(0, height, 8 * max_v):
        for col in range(0, width, 8 * max_h):
            planes = []
            for number, table, dc, ac, horizontal, vertical in selectors:
                blocks = []
                for _ in range(horizontal * vertical):
                    previous[number], values = block(bits, table, dc, ac, previous[number])
                    blocks.append(values)
                planes.append((horizontal, vertical, blocks))
            for y in range(min(8 * max_v, height - row)):
                for x in range(min(8 * max_h, width - col)):
                    values = []
                    for horizontal, vertical, blocks in planes:
                        row_y = y * vertical // max_v
                        col_x = x * horizontal // max_h
                        tile = blocks[row_y // 8 * horizontal + col_x // 8]
                        values.append(tile[8 * (row_y % 8) + col_x % 8])
                    Y, *chroma = values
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


def encode_rgb(host, width, height, pixels, quality, sampling):
    args = [width, height, {"bytes": pixels.hex()}, quality, sampling]
    request = json.dumps({"function": "picture.encode_rgb", "args": args}).encode()
    return json.loads(invoke(host, request=request))


def reconstructed_rgb(width, height, rgb, dx, dy):
    planes = [
        (sample(0.299 * r + 0.587 * g + 0.114 * b),
         sample(128 - 0.168736 * r - 0.331264 * g + 0.5 * b),
         sample(128 + 0.5 * r - 0.418688 * g - 0.081312 * b))
        for r, g, b in zip(rgb[::3], rgb[1::3], rgb[2::3], strict=True)
    ]
    ideal = bytearray()
    for y in range(height):
        for x in range(width):
            left, top = x // dx * dx, y // dy * dy
            region = [
                planes[min(top + sy, height - 1) * width + min(left + sx, width - 1)]
                for sy in range(dy) for sx in range(dx)
            ]
            cb, cr = (sum(p[channel] for p in region) / len(region) - 128 for channel in (1, 2))
            y_value = planes[y * width + x][0]
            ideal.extend((sample(y_value + 1.402 * cr),
                          sample(y_value - 0.34414 * cb - 0.71414 * cr),
                          sample(y_value + 1.772 * cb)))
    return ideal


def exercise_sampled(hosts):
    for width, height in ((1, 1), (1, 17), (19, 1), (19, 21), (32, 16), (33, 25)):
        pixels = bytes(value for y in range(height) for x in range(width) for value in (
            24 + (x * 29 + y * 7) % 192, 24 + (x * 5 + y * 17) % 192, 24 + (x * 11 + y * 3) % 192))
        for name, factor, dx, dy in (("Y444", 0x11, 1, 1), ("Y422", 0x21, 2, 1), ("Y420", 0x22, 2, 2)):
            replies = [encode_rgb(host, width, height, pixels, 100, name) for host in hosts]
            assert replies[0] == replies[1] and replies[0]["tag"] == "Ok", (width, height, name)
            image = octets(replies[0]["values"][0])
            shape, reference, _ = decode(image, luma_sampling=factor)
            assert shape == (width, height, 3)
            ideal = reconstructed_rgb(width, height, pixels, dx, dy)
            assert max(abs(a - b) for a, b in zip(reference, ideal, strict=True)) <= 6, (width, height, name)
            for host in hosts:
                if name == "Y444":
                    assert image == encode(host, width, height, 3, pixels, 100)
                result = decode_amber(host, image, width * height)
                assert result["tag"] == "Ok"
                *dimensions, wire = result["values"][0]["values"]
                assert dimensions == [width, height, 3]
                assert max(abs(a - b) for a, b in zip(octets(wire), reference, strict=True)) <= 4

    for host in hosts:
        assert encode_rgb(host, 1, 1, b"ab", 85, "Y420") == {"tag": "Err", "values": ["InvalidImage"]}
        assert encode_rgb(host, 1, 1, b"abc", 101, "Y422") == {"tag": "Err", "values": ["InvalidQuality"]}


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
        assert decode_amber(host, progressive, limit) == {"tag": "Err", "values": ["Malformed"]}


def scan_markers(image):
    scans = []
    cursor = 2
    while cursor + 1 < len(image):
        assert image[cursor] == 255
        marker = cursor
        cursor += 1
        while image[cursor] == 255:
            cursor += 1
        tag = image[cursor]
        cursor += 1
        if tag == 217:
            return scans
        length, = struct.unpack_from(">H", image, cursor)
        cursor += length
        if tag != 218:
            continue
        entropy = cursor
        restarts = []
        while True:
            position = image.index(255, cursor)
            cursor = position + 1
            while image[cursor] == 255:
                cursor += 1
            octet = image[cursor]
            cursor += 1
            if 208 <= octet <= 215:
                restarts.append(cursor - 1)
            elif octet != 0:
                scans.append((marker, entropy, position, restarts))
                cursor = position
                break
    raise AssertionError("missing EOI in fixture")


def jpeg_segment(marker, payload):
    return bytes([255, marker]) + struct.pack(">H", len(payload) + 2) + payload


def zero_scan(selectors, first, last, bits):
    participants = bytes([len(selectors)]) + b"".join(bytes([component, 0]) for component in selectors)
    # All fixture Huffman codes and EOB run extension bits are zero.
    entropy = bytes([0]) * (bits // 8)
    if bits % 8:
        entropy += bytes([(1 << (8 - bits % 8)) - 1])
    return jpeg_segment(218, participants + bytes([first, last, 0])) + entropy


def zero_frame(width, channels, ac_symbol):
    quantization = jpeg_segment(219, bytes([0]) + bytes([1]) * 64)
    comps = b"".join(bytes([component, 0x11, 0]) for component in range(1, channels + 1))
    shape = jpeg_segment(194, struct.pack(">BHHB", 8, 8, width, channels) + comps)
    lengths = b"\x01" + bytes(15)
    tables = jpeg_segment(196, b"\x00" + lengths + b"\x00" + b"\x10" + lengths + bytes([ac_symbol]))
    return b"\xff\xd8" + quantization + shape + tables


def exercise_progressive(hosts):
    fixtures = Path(__file__).resolve().with_name("jpeg-progressive-fixtures")
    # Each pair is an ImageMagick encode from the same raster, sampling and quality.
    shapes = {"gray": (19, 17, 1), "rgb444": (23, 21, 3), "rgb422": (29, 19, 3),
              "rgb420": (35, 27, 3), "sparse": (97, 49, 1)}
    malformed = {"tag": "Err", "values": ["Malformed"]}
    limited = {"tag": "Err", "values": ["OutputLimit"]}
    for name, (width, height, components) in shapes.items():
        baseline = (fixtures / f"{name}-baseline.jpg").read_bytes()
        progressive = (fixtures / f"{name}-progressive.jpg").read_bytes()
        scans = scan_markers(progressive)
        assert b"\xff\xc2" in progressive and len(scans) >= 6
        assert any((progressive[entropy - 1] >> 4) > 0 for _, entropy, _, _ in scans)
        count = width * height
        for host in hosts:
            reference = decode_amber(host, baseline, count)
            result = decode_amber(host, progressive, count)
            assert reference["tag"] == "Ok" and result == reference, (name, result["tag"], reference["tag"])
            assert result["values"][0]["values"][:3] == [width, height, components]
            assert decode_amber(host, progressive, count - 1) == limited
            assert decode_amber(host, progressive[:-2], count) == malformed

            start, entropy, end, restarts = scans[0]
            repeated_dc = progressive[:end] + progressive[start:end] + progressive[end:]
            assert decode_amber(host, repeated_dc, count) == malformed
            refine = next(entropy for _, entropy, _, _ in scans
                          if progressive[entropy - 3] > 0 and progressive[entropy - 1] >> 4 > 0)
            wrong_precision = progressive[:refine - 1] + b"\x54" + progressive[refine:]
            assert decode_amber(host, wrong_precision, count) == malformed
            if restarts:
                wrong_restart = progressive[:restarts[0]] + b"\xd2" + progressive[restarts[0] + 1:]
                assert decode_amber(host, wrong_restart, count) == malformed
            else:
                assert name == "sparse"

    for host in hosts:
        end = b"\xff\xd9"
        # A single AC code ends two bands. It must not cross the end of the scan.
        eob = zero_scan([1], 1, 63, 2)
        single = zero_frame(8, 1, 0x10) + zero_scan([1], 0, 0, 1) + eob + end
        assert decode_amber(host, single, 64) == malformed
        pair = zero_frame(16, 1, 0x10) + zero_scan([1], 0, 0, 2) + eob + end
        decoded = decode_amber(host, pair, 128)
        assert decoded["tag"] == "Ok" and octets(decoded["values"][0]["values"][3]) == bytes([128]) * 128

        # DC may interleave only a subset of frame components in their declared order.
        plane_set = zero_frame(16, 3, 0)
        dc = zero_scan([1, 3], 0, 0, 4) + zero_scan([2], 0, 0, 2)
        ac = b"".join(zero_scan([component], 1, 63, 2) for component in (1, 2, 3))
        rgb = decode_amber(host, plane_set + dc + ac + end, 128)
        assert rgb["tag"] == "Ok" and octets(rgb["values"][0]["values"][3]) == bytes([128]) * 384
        reversed_dc = zero_scan([3, 1], 0, 0, 4)
        assert decode_amber(host, plane_set + reversed_dc + zero_scan([2], 0, 0, 2) + ac + end, 128) == malformed
        unintroduced = plane_set + ac + dc + end
        assert decode_amber(host, unintroduced, 128) == malformed

        # A progressive Adobe RGB frame with DC values +64, -64 and 0.
        dqt = jpeg_segment(219, bytes([0]) + bytes([1]) * 64)
        profiles = b"Adobe" + struct.pack(">HHHB", 100, 0, 0, 0)
        frame = jpeg_segment(194, b"\x08\x00\x08\x00\x08\x03\x01\x11\x00\x02\x11\x00\x03\x11\x00")
        dc_table = b"\x00\x01\x01" + bytes(14) + b"\x07\x00"
        ac_table = b"\x10\x01" + bytes(15) + b"\x00"
        sos = jpeg_segment(218, b"\x03\x01\x00\x02\x00\x03\x00\x00\x00\x00")
        adobe = b"\xff\xd8" + jpeg_segment(238, profiles) + dqt + frame + jpeg_segment(196, dc_table + ac_table)
        adobe += sos + b"\x40\x3f\xbf" + b"".join(zero_scan([i], 1, 63, 1) for i in (1, 2, 3)) + end
        decoded = decode_amber(host, adobe, 64)
        assert decoded["tag"] == "Ok" and octets(decoded["values"][0]["values"][3]) == bytes([136, 120, 128]) * 64


def exercise_sequential(hosts):
    fixtures = Path(__file__).resolve().with_name("jpeg-sequential-fixtures")
    reference, split, mixed = ((fixtures / name).read_bytes()
                               for name in ("single.jpg", "split.jpg", "mixed.jpg"))
    limit = 39 * 27
    malformed = {"tag": "Err", "values": ["Malformed"]}
    limited = {"tag": "Err", "values": ["OutputLimit"]}
    assert [len(scan_markers(image)) for image in (reference, split, mixed)] == [1, 3, 2]
    assert all(b"\xff\xc0" in image for image in (reference, split, mixed))
    for host in hosts:
        expected = decode_amber(host, reference, limit)
        assert expected["tag"] == "Ok" and expected["values"][0]["values"][:3] == [39, 27, 3]
        for image in (split, mixed):
            assert decode_amber(host, image, limit) == expected
            extended = image.replace(b"\xff\xc0", b"\xff\xc1", 1)
            assert decode_amber(host, extended, limit) == expected
            assert decode_amber(host, image, limit - 1) == limited

            scans = scan_markers(image)
            _, _, _, restarts = scans[0]
            assert restarts
            wrong_restart = image[:restarts[0]] + b"\xd2" + image[restarts[0] + 1:]
            assert decode_amber(host, wrong_restart, limit) == malformed
            start, _, end, _ = scans[0]
            repeated = image[:end] + image[start:end] + image[end:]
            assert decode_amber(host, repeated, limit) == malformed
            missing = image[:scans[-1][0]] + b"\xff\xd9"
            assert decode_amber(host, missing, limit) == malformed

        selector = scan_markers(mixed)[0][0] + 5
        reversed_mcu = mixed[:selector] + mixed[selector+2:selector+4] + mixed[selector:selector+2] + mixed[selector+4:]
        assert decode_amber(host, reversed_mcu, limit) == malformed


def exercise_cmyk(hosts):
    fixtures = Path(__file__).resolve().with_name("jpeg-cmyk-fixtures")
    limit = 37 * 21
    limited = {"tag": "Err", "values": ["OutputLimit"]}
    malformed = {"tag": "Err", "values": ["Malformed"]}
    for family, layouts in (("cmyk", (0, 3)), ("adobe-cmyk", (0, 1, 3)), ("adobe-ycck", (0, 2, 3))):
        # libjpeg made each JPEG with the same four input planes, quality and restart interval.
        # The reference RGB is from libjpeg's four-channel output with nearest upsampling,
        # using the Adobe or unmarked CMYK polarity before the black-channel multiplication.
        reference = (fixtures / f"{family}.rgb").read_bytes()
        images = [(fixtures / f"{family}-{layout}.jpg").read_bytes() for layout in layouts]
        across_backends = None
        for host in hosts:
            baseline = None
            for layout, image in zip(layouts, images):
                scan_count = len(scan_markers(image))
                assert scan_count == {0: 1, 1: 4, 2: 3, 3: 18}[layout]
                reply = decode_amber(host, image, limit)
                assert reply["tag"] == "Ok", (family, layout, reply)
                fields = reply["values"][0]["values"]
                assert fields[:3] == [37, 21, 3]
                rgb = octets(fields[3])
                errors = [abs(actual - expected) for actual, expected in zip(rgb, reference, strict=True)]
                assert max(errors) <= 4 and sum(errors) <= len(errors), (family, layout, max(errors))
                if baseline is None:
                    baseline = rgb
                else:
                    assert rgb == baseline, (family, layout)
                assert decode_amber(host, image, limit - 1) == limited

            if across_backends is None:
                across_backends = baseline
            else:
                assert baseline == across_backends, family

            if family == "adobe-cmyk":
                split = images[1]
                missing_black = split[:scan_markers(split)[-1][0]] + b"\xff\xd9"
                assert decode_amber(host, missing_black, limit) == malformed
            if family != "cmyk":
                source = images[0]
                transform = source.index(b"Adobe") + 11
                unknown = source[:transform] + b"\x01" + source[transform+1:]
                assert decode_amber(host, unknown, limit) == {"tag": "Err", "values": ["Unsupported"]}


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
fn encode_rgb(width: Int, height: Int, pixels: String, quality: Int, sampling: jpeg.Sampling) -> Result<String, jpeg.Error> effects {} {
  return jpeg.encode_rgb(width, height, pixels, quality, sampling);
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
    invoke(wasi, "build", project.as_posix(), "--cache", cache.as_posix(),
           "--aot", "--target", "wasm32-wasip3", "-o", guest.as_posix())
    hosts = ([str(machine)], [wasmtime, "run", "--dir", ".", str(guest)])
    exercise(hosts)
    exercise_sampled(hosts)
    exercise_external(hosts)
    exercise_progressive(hosts)
    exercise_sequential(hosts)
    exercise_cmyk(hosts)

print("Native and Preview 3 agree on baseline and subsampled encoding, sequential and progressive decoding, CMYK/YCCK, and restart markers")
