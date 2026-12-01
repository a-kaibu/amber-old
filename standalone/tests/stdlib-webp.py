from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(value).resolve()) for value in sys.argv[1:])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}
fixtures = Path(__file__).resolve().with_name("webp-fixtures")
vp8_fixtures = fixtures.with_name("vp8-fixtures")

# The files were encoded independently by ImageMagick's WebP delegate. The
# hashes refer to the row-major RGBA that ImageMagick recovered from them.
samples = [
    ("solid", 7, 3, "be87e3067e5d741fe808f4650c3174f65983448a7758dfcec79643f133fd911f"),
    ("palette", 21, 7, "ae14e7d0d981c9d038700c08f67d87782ea0fa7c80a1eb9266ca7887fc199536"),
    ("gradient", 33, 30, "8d1367369cc26da179355a18393ce1b5a72ce25b2438e75c5efaff9c9cf932a6"),
    ("noise", 37, 19, "c10ab2607e74b33ee6bc9d441bfd6edd413e72d6553a594caf9a3aa8f53b44b5"),
    ("repeat", 47, 31, "b793ab934035450a5d7d1d301b422a2b5a2477986f6c3f62b323bc3454f2986c"),
    ("blocks", 128, 96, "045d0a3315a4ff1b8cf8004b30f6516dae52428b7be9aa9d7ce0cf633caa97e0"),
]

# libwebp's WebPDecodeRGBA, including filtered chroma and straight alpha.
lossy_samples = [
    (vp8_fixtures / "odd.webp", 31, 19, "5b9210569c9878113a2a6e1aad01a9a9e499a4a08adfdc0307e13ce795881e50"),
    (vp8_fixtures / "alpha.webp", 29, 21, "2220cca243eec6287252163c6eaabceef9b72ce69bb03feef17a785bd2afed28"),
    (fixtures / "vp8-1x1.webp", 1, 1, "ea8485fd83e52e9e6c5316bb75aae2dbb5c10dcb3694c9d113b3c1b5ae443bdc"),
    (fixtures / "vp8-1x9.webp", 1, 9, "f229747539df647fd5121b6fc3846f115f7ee9453271a0c5f569734c702465ac"),
    (fixtures / "vp8-8x1.webp", 8, 1, "720dfe26e232e341c30433e2109aecd190fff5318f8b7ebb5b44a137f0b118d3"),
    (fixtures / "vp8-18x12.webp", 18, 12, "e879c90a46f8fabf4ea920943b62d59233662edec764a7b21d3beb140f5fe840"),
    (fixtures / "vp8-alpha-gradient.webp", 31, 19, "d25151b06cd309f63cd37173c93e5468302686c4ce86e6294ed10569c84d8878"),
]


def invoke(host, *arguments, request=None):
    command = [*host, *map(str, arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=240)
    assert result.returncode == 0, (command, result.returncode, result.stderr, result.stdout[:300])
    return result.stdout


def decode(host, image, limit):
    return call(host, "decode", {"bytes": image.hex()}, limit)


def call(host, function, *args):
    request = json.dumps({"function": f"picture.{function}", "args": args}).encode()
    return json.loads(invoke(host, request=request))


def rgba(result, width, height):
    assert result["tag"] == "Ok", result
    image, = result["values"]
    assert image["tag"] == "Pixels"
    w, h, channels, encoded = image["values"]
    assert (w, h, channels) == (width, height, 4)
    pixels = octets(encoded)
    assert len(pixels) == 4 * width * height
    return pixels


def octets(encoded):
    return bytes.fromhex(encoded["bytes"]) if isinstance(encoded, dict) else encoded.encode()


def refused(error):
    return {"tag": "Err", "values": [error]}


def chunk(tag, payload, pad=0):
    return tag + len(payload).to_bytes(4, "little") + payload + bytes([pad]) * (len(payload) % 2)


def riff(*chunks):
    payload = b"WEBP" + b"".join(chunks)
    return b"RIFF" + len(payload).to_bytes(4, "little") + payload


class Bits:
    def __init__(self):
        self.values = []

    def put(self, value, count):
        self.values.extend((value >> bit) & 1 for bit in range(count))

    def code(self, value, count):
        self.values.extend((value >> bit) & 1 for bit in reversed(range(count)))

    def finish(self):
        return bytes(sum(bit << j for j, bit in enumerate(self.values[i:i + 8]))
                     for i in range(0, len(self.values), 8))


def constant_codes(bits, *literals):
    for literal in literals:
        bits.put(1, 1)
        bits.put(0, 1)
        bits.put(int(literal > 1), 1)
        bits.put(literal, 8 if literal > 1 else 1)


def cache_image():
    # A deliberate 2328-symbol alphabet reaches beyond the DEFLATE alphabet.
    # A hit on an unused cache slot gives zero. The following literal then
    # updates the same slot, so the next hit must recover the literal.
    r, g, b, a = (2, 9, 87, 217)
    color = b + (g << 8) + (r << 16) + (a << 24)
    cache = ((0x1E35A7BD * color) & 0xFFFFFFFF) >> 21
    lengths = [0] * (280 + 2048)
    lengths[g] = lengths[280 + cache] = 1
    bits = Bits()
    bits.put(0, 1)  # No transforms.
    bits.put(1, 1)
    bits.put(11, 4)
    bits.put(0, 1)  # A single Huffman group.
    bits.put(0, 1)  # The green/cache tree uses normal code lengths.
    bits.put(0, 4)  # Four entries in the code-length alphabet.
    for length in (0, 2, 1, 2):
        bits.put(length, 3)
    bits.put(0, 1)
    index = 0
    while index < len(lengths):
        if lengths[index] == 1:
            bits.code(2, 2)
            index += 1
        else:
            run = 1
            while run < 138 and index + run < len(lengths) and lengths[index + run] == 0:
                run += 1
            if run < 11:
                bits.put(0, run)
            else:
                bits.code(3, 2)
                bits.put(run - 11, 7)
            index += run
    constant_codes(bits, r, b, a, 0)
    for symbol in (1, 0, 1):
        bits.put(symbol, 1)
    header = ((1 << 28) + 2).to_bytes(4, "little")
    return riff(chunk(b"VP8L", b"\x2f" + header + bits.finish())), bytes(4) + bytes((r, g, b, a)) * 2


def transformed_image():
    bits = Bits()
    bits.put(1, 1)
    bits.put(1, 2)  # Color transform, with one four-by-four tile.
    bits.put(0, 3)
    bits.put(0, 1)
    constant_codes(bits, 224, 16, 64, 255, 0)
    bits.put(1, 1)
    bits.put(2, 2)  # Subtract green.
    bits.put(0, 1)
    bits.put(0, 1)
    bits.put(0, 1)
    constant_codes(bits, 20, 7, 9, 0, 0)
    header = ((1 << 28) + 1).to_bytes(4, "little")
    return riff(chunk(b"VP8L", b"\x2f" + header + bits.finish())), bytes((67, 20, 42, 0)) * 2


def alpha_deltas(alpha, width, height, mode):
    for y in range(height):
        for x in range(width):
            i = y * width + x
            above = alpha[i - width] if y else 0
            left = alpha[i - 1] if x else above
            if mode == 0:
                prediction = 0
            elif mode == 1 or y == 0:
                prediction = left
            elif mode == 2 or x == 0:
                prediction = above
            else:
                prediction = min(255, max(0, left + above - alpha[i - width - 1]))
            yield (alpha[i] - prediction) % 256


def verify_lossy(host):
    for path, width, height, digest in lossy_samples:
        picture = path.read_bytes()
        pixels = rgba(decode(host, picture, width * height), width, height)
        assert sha256(pixels).hexdigest() == digest, path.name
        assert decode(host, picture, width * height - 1) == refused("OutputLimit"), path.name

    opaque = (vp8_fixtures / "odd.webp").read_bytes()
    width, height = 31, 19
    count = width * height
    color = opaque[12:]
    canvas = b"\x10\0\0\0" + (width - 1).to_bytes(3, "little") + (height - 1).to_bytes(3, "little")
    header = chunk(b"VP8X", canvas)
    alpha = bytes((37 * x + 79 * y + 53 * (x * y % 5)) % 256 for y in range(height) for x in range(width))
    pixels = bytearray(rgba(decode(host, opaque, count), width, height))
    assert pixels[3::4] == b"\xff" * count
    pixels[3::4] = alpha
    for mode in range(4):
        deltas = bytes(alpha_deltas(alpha, width, height, mode))
        preprocessed = 16 if mode == 3 else 0
        payload = bytes([4 * mode + preprocessed]) + deltas
        picture = riff(header, chunk(b"ALPH", payload), color)
        assert rgba(decode(host, picture, count), width, height) == pixels, mode

    alphas = chunk(b"ALPH", b"\0" + alpha)
    assert decode(host, riff(alphas, color), count) == refused("Malformed")
    assert decode(host, riff(header, color, alphas), count) == refused("Malformed")
    assert decode(host, riff(header, alphas, alphas, color), count) == refused("Malformed")
    assert decode(host, riff(header, alphas, (fixtures / "solid.webp").read_bytes()[12:]), count) == refused("Malformed")
    assert decode(host, riff(header, alphas, color, color), count) == refused("Malformed")
    assert decode(host, riff(chunk(b"VP8X", canvas[:4] + b"\x1f" + canvas[5:]), alphas, color), count) == refused("Malformed")
    for payload in (b"", b"\0", b"\0" + alpha[:-1], b"\0" + alpha + b"\0", b"\x01\xff", b"\x02" + alpha):
        assert decode(host, riff(header, chunk(b"ALPH", payload), color), count) == refused("Malformed")
    size = int.from_bytes(color[4:8], "little")
    payload = color[8:8 + size]
    interframe = bytes([payload[0] | 1]) + payload[1:]
    assert decode(host, riff(chunk(b"VP8 ", interframe)), count) == refused("Unsupported")
    assert decode(host, riff(chunk(b"VP8 ", payload[:3] + b"\x00\x00\x00" + payload[6:])), count) == refused("Malformed")


def animation_chunks(data):
    start = 12
    while start < len(data):
        size = int.from_bytes(data[start + 4:start + 8], "little")
        end = start + 8 + size + size % 2
        yield data[start:end]
        start = end
    assert start == len(data)


def unwrap(response):
    assert response["tag"] == "Ok", response
    value, = response["values"]
    return value


def animation_frames(host, data, width, height, background):
    state = unwrap(call(host, "open", {"bytes": data.hex()}, width * height, background))
    for _ in range(6):
        shown = unwrap(call(host, "next", state))
        assert shown["tag"] == "Display"
        duration, elapsed, picture, state = shown["values"]
        yield duration, elapsed, rgba({"tag": "Ok", "values": [picture]}, width, height)
    assert unwrap(call(host, "next", state)) == "End"
    assert unwrap(call(host, "next", state)) == "End"


def verify_animation(host):
    # WebPAnimDecoderGetNext (MODE_RGBA) on partial VP8/ALPH/VP8L frames,
    # including a zero duration and a full frame that clears the next canvas.
    expected = [
        (37, 37, "fd42f789af2314ac83d9f3126c093fd46718137d397e3965ccee6f5417bbb207"),
        (23, 60, "c9d29442954ba730eba875fcb80d5f8923d5bb298aaaf30f991a422a72178802"),
        (0, 60, "580a7425e3280304f4fc2e717b26e8eac4741ad9d62ac4b75aedb3412e87c532"),
        (9, 69, "6697a509628ced3eff295fec7cc8c48236ab46b3607a374fc7e44cb9c3370cb6"),
        (111, 180, "edc7c31708a83f4a66899c7ce488cfc0804a240bda138304a5927160d9ab1325"),
        (17, 197, "4e2be4b0067bbbfa098ce23f466ad2c29b46bbd9e861887d0ad05229d5b76289"),
    ]
    data = (fixtures / "animation-mixed.webp").read_bytes()
    width, height = 40, 26
    count = width * height
    wire = {"bytes": data.hex()}
    metadata = unwrap(call(host, "info", wire))
    assert metadata["tag"] == "Header"
    w, h, loops, color, frames, duration = metadata["values"]
    background = bytes.fromhex("7953317f")
    assert (w, h, loops, octets(color), frames, duration) == (width, height, 3, background, 6, 197)
    assert call(host, "open", wire, count - 1, False) == refused("OutputLimit")
    assert decode(host, data, count) == refused("Unsupported")
    actual = [(duration, elapsed, sha256(pixels).hexdigest())
              for duration, elapsed, pixels in animation_frames(host, data, width, height, False)]
    assert actual == expected, actual

    with_bg = [pixels for _, _, pixels in animation_frames(host, data, width, height, True)]
    assert with_bg[0][:4] == with_bg[-1][:4] == background
    disposed = 4 * (17 * width + 28)
    assert with_bg[1][disposed:disposed + 4] != background
    assert with_bg[2][disposed:disposed + 4] == background
    assert sha256(with_bg[4]).hexdigest() == expected[4][2]

    extended, anim, first, *_ = animation_chunks(data)
    infinite = riff(extended, anim[:-2] + b"\0\0", first)
    assert unwrap(call(host, "info", {"bytes": infinite.hex()}))["values"][2] == 0
    rect_outside = first[:8] + b"\xff\xff\xff" + first[11:]
    for broken in (data[:-1], riff(extended, first), riff(extended, anim),
                   riff(extended, anim, anim, first), riff(extended, anim, rect_outside),
                   riff(extended, anim, chunk(b"JUNK", b"x", pad=1), first)):
        assert call(host, "info", {"bytes": broken.hex()}) == refused("Malformed")
    assert call(host, "info", {"bytes": (fixtures / "solid.webp").read_bytes().hex()}) == refused("Unsupported")
    # The declared frame rectangle fits the canvas, but disagrees with VP8.
    mismatch = first[:14] + bytes([first[14] - 1]) + first[15:]
    broken = riff(extended, anim, mismatch)
    state = unwrap(call(host, "open", {"bytes": broken.hex()}, count, False))
    assert call(host, "next", state) == refused("Malformed")


def exercise(host):
    for name, width, height, digest in samples:
        picture = (fixtures / (name + ".webp")).read_bytes()
        pixels = rgba(decode(host, picture, width * height), width, height)
        assert sha256(pixels).hexdigest() == digest, name
        assert decode(host, picture, width * height - 1) == refused("OutputLimit")

    image, expected = cache_image()
    assert rgba(decode(host, image, 3), 3, 1) == expected
    image, expected = transformed_image()
    assert rgba(decode(host, image, 2), 2, 1) == expected
    solid = (fixtures / "solid.webp").read_bytes()
    chunks = solid[12:]
    canvas = b"\x18\0\0\0\x06\0\0\x02\0\0"
    extended = riff(chunk(b"VP8X", canvas), chunks, chunk(b"EXIF", b"Exif\0\0"))
    assert rgba(decode(host, extended, 21), 7, 3) == rgba(decode(host, solid, 21), 7, 3)
    bad_canvas = canvas[:4] + b"\x07" + canvas[5:]
    assert decode(host, riff(chunk(b"VP8X", bad_canvas), chunks), 21) == refused("Malformed")
    assert decode(host, riff(chunk(b"JUNK", b"x", pad=1), chunks), 21) == refused("Malformed")
    assert decode(host, riff(chunks, chunks), 21) == refused("Malformed")
    assert decode(host, solid[:-1], 21) == refused("Malformed")
    assert decode(host, riff(chunk(b"VP8 ", b"short")), 21) == refused("Malformed")
    assert decode(host, riff(chunk(b"VP8X", bytes([2]) + canvas[1:]), chunks), 21) == refused("Unsupported")
    noise = (fixtures / "noise.webp").read_bytes()
    length = int.from_bytes(noise[16:20], "little")
    assert noise[12:16] == b"VP8L" and length > 16
    assert decode(host, riff(chunk(b"VP8L", noise[20:20 + length - 8])), 37 * 19) == refused("Malformed")
    verify_lossy(host)
    verify_animation(host)


with tempfile.TemporaryDirectory(prefix="stdlib-webp-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["webp_animation"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "picture.amber").write_text("""module picture layer app;
fn decode(input: String, limit: Int) -> Result<webp.Image, webp.Error> effects {}
  requires limit >= 0;
{
  return webp.decode(input, limit);
}

fn info(input: String) -> Result<webp_animation.Info, webp.Error> effects {} {
  return webp_animation.info(input);
}

fn open(input: String, limit: Int, background: Bool) -> Result<webp_animation.Cursor, webp.Error> effects {}
  requires limit >= 0;
{
  return webp_animation.open(input, limit, background);
}

fn next(cursor: webp_animation.Cursor) -> Result<webp_animation.Step, webp.Error> effects {} {
  return webp_animation.next(cursor);
}
""")
    machine = work / ("webp.exe" if windows else "webp")
    guest = work / "webp.wasm"
    cache = work / "proof-cache"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", machine)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", guest)
    exercise([str(machine)])
    exercise([wasmtime, "run", "--dir", ".", str(guest)])

print("Amber WebP stills and composited animation frames match reference RGBA and timing")
