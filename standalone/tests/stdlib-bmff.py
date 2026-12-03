import hashlib
import json
import os
from pathlib import Path
import subprocess
import struct
import sys
import tempfile
import zlib


amber, wasmtime, component = (str(Path(value).resolve()) for value in sys.argv[1:])
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}
fixtures = Path(__file__).resolve().with_name("bmff-fixtures")


def invoke(command, *arguments, request=None, timeout=360):
    command = [*command, *map(str, arguments)]
    outcome = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=timeout)
    assert outcome.returncode == 0, (command, outcome.returncode, outcome.stderr, outcome.stdout[:300])
    return outcome.stdout


def request(command, function, content, *arguments):
    wire = json.dumps({"function": "media." + function, "args": [{"bytes": content.hex()}, *arguments]})
    return json.loads(invoke(command, request=wire.encode()))


def ok(response, tag):
    assert response["tag"] == "Ok", response
    value, = response["values"]
    assert value["tag"] == tag, value
    return value["values"]


def refused(error):
    return {"tag": "Err", "values": [error]}


def binary(value):
    return bytes.fromhex(value["bytes"]) if isinstance(value, dict) else value.encode()


def uint(*words, size=4):
    return b"".join(word.to_bytes(size, "big") for word in words)


def box(tag, payload, extended=False):
    if extended:
        return uint(1) + tag + uint(len(payload) + 16, size=8) + payload
    return uint(len(payload) + 8) + tag + payload


def full(tag, header, payload):
    return box(tag, uint(header) + payload)


def avif_idat(coded, method=1, protection=0, association=3, config=bytes.fromhex("81000c00"), width=32):
    item = 65542
    handle = full(b"hdlr", 0, bytes(4) + b"pict" + bytes(12) + b"\0")
    primary = full(b"pitm", 1 << 24, uint(item))
    info = full(b"infe", 3 << 24, uint(item) + uint(protection, size=2) + b"av01primary\0")
    items = full(b"iinf", 1 << 24, uint(1) + info)
    # Extended-size UUID property and a 16-bit essential association index.
    properties = box(b"ipco", box(b"uuid", bytes(16) + b"opaque", extended=True)
                     + full(b"ispe", 0, uint(width, 24)) + box(b"av1C", config))
    other_item = uint(65541) + b"\x01" + uint(1, size=2)
    primary_item = uint(item) + b"\x02" + uint(2, 32768 + association, size=2)
    associations = full(b"ipma", (1 << 24) + 1, uint(2) + other_item + primary_item)
    # The item extents are in reverse physical order in the idat box.
    split = 9
    item_data = b"_base" + coded[split:] + b"_" + coded[:split]
    header = bytes((0x88, 0x84)) + uint(1, item) + uint(method, 0, size=2)
    first_extent = uint(1) + uint(len(coded) - split + 1, split, size=8)
    second_extent = uint(2) + uint(0, len(coded) - split, size=8)
    locations = full(b"iloc", 2 << 24, header + uint(5, size=8) + uint(2, size=2) + first_extent + second_extent)
    meta = full(b"meta", 0, handle + primary + locations + items + box(b"iprp", properties + associations)
                + box(b"idat", item_data))
    return box(b"ftyp", b"mif1" + bytes(4) + b"avif") + meta


def avif_tests(command):
    # FFmpeg/libaom 32x24 still image. FFprobe reports AV1 payload at 289, size 221.
    fixture = (fixtures / "testsrc.avif").read_bytes()
    coded = fixture[289:510]
    assert fixture[285:289] == b"mdat"
    until_eof = fixture[:281] + bytes(4) + fixture[285:]
    for content, item in ((fixture, 1), (until_eof, 1), (avif_idat(coded), 65542)):
        metadata = ok(request(command, "image", content, len(coded)), "Coded")
        assert metadata[:3] == [item, 32, 24], metadata[:3]
        assert binary(metadata[3]) == bytes.fromhex("81000c00")
        assert binary(metadata[4]) == coded
        assert request(command, "image", content, len(coded) - 1) == refused("OutputLimit")
        sequence = ok(request(command, "image_sequence", content, len(coded)), "Coded")
        assert sequence[:3] == [item, 32, 24]
        assert sequence[3] == {"tag": "Sequence", "values": reduced_sequence(0, 8, False, False, True)}
        assert request(command, "image_sequence", content, len(coded) - 1) == refused("OutputLimit")

    assert request(command, "image", fixture[:-1], len(coded)) == refused("Malformed")
    assert request(command, "image", avif_idat(coded, method=2), len(coded)) == refused("Unsupported")
    assert request(command, "image", avif_idat(coded, protection=1), len(coded)) == refused("Unsupported")
    assert request(command, "image", avif_idat(coded, association=4), len(coded)) == refused("Malformed")
    assert request(command, "image", box(b"ftyp", b"avis" + bytes(4)), len(coded)) == refused("Unsupported")
    length = 2 + coded[1]
    sequence_obu = coded[:length]
    config = bytes.fromhex("81000c00")
    assert ok(request(command, "image_sequence", avif_idat(coded, config=config + sequence_obu), len(coded)), "Coded")[:3] == [65542, 32, 24]
    length_limit = len(coded) + length
    malformed = [
        avif_idat(coded, config=bytes.fromhex("81004c00")),
        avif_idat(coded, config=bytes.fromhex("81000c01")),
        avif_idat(coded, config=config + sequence_obu[:-1]),
        avif_idat(coded, config=config + sequence_obu[:-1] + bytes((sequence_obu[-1] ^ 1,))),
        avif_idat(coded, config=config + b"\x2a\x00" + sequence_obu),
        avif_idat(coded, config=config + sequence_obu + b"\x28"),
        avif_idat(coded, width=33),
        avif_idat(coded[length:]),
        avif_idat(sequence_obu + coded),
    ]
    for content in malformed:
        assert request(command, "image_sequence", content, length_limit) == refused("Malformed")


def avif_alpha_tests(command):
    # ImageMagick produced the 8-bit image. The 10- and 12-bit masks were
    # generated as integer sample arrays and encoded losslessly with libaom.
    # The last fixture uses 32-bit IDs, idat extents, and a prem reference.
    cases = (
        ("avif-alpha8.avif", 8, False, "383ee79d9014d2f6ac7058566e6fc1f4f710d457e3a237c60c46645f14eab6c6"),
        ("avif-alpha10.avif", 10, False, "b04e6111293e9b9edac7bc988e7024762636fc09302474ba11974c953abaef6d"),
        ("avif-alpha12.avif", 12, False, "3658962a5ac64a762dfbd5cca7997b68914d0094fc662271d0ebe7303d4c558e"),
        ("avif-alpha-idat32.avif", 8, True, "383ee79d9014d2f6ac7058566e6fc1f4f710d457e3a237c60c46645f14eab6c6"),
    )
    limit = 48 * 32
    for name, depth, premultiplied, digest in cases:
        data = (fixtures / name).read_bytes()
        primary, auxiliary, prem = ok(request(command, "image_photo", data, len(data)), "Items")
        assert prem == premultiplied
        assert primary["tag"] == "Coded" and auxiliary["tag"] == "Some"
        alpha, = auxiliary["values"]
        assert alpha["tag"] == "Coded"
        assert primary["values"][1:3] == alpha["values"][1:3] == [48, 32]
        assert primary["values"][0] != alpha["values"][0]
        encoded_size = sum(len(binary(image["values"][4])) for image in (primary, alpha))
        assert request(command, "image_photo", data, encoded_size) == variant("Ok", variant("Items", primary, auxiliary, prem))
        assert request(command, "image_photo", data, encoded_size - 1) == refused("OutputLimit")

        decoded = request(command, "decode_image_alpha", data, limit)
        assert decoded["tag"] == "Raster", (name, decoded)
        color, mask, prem = decoded["values"]
        assert color == request(command, "decode_image", data, limit)
        assert color["tag"] == "Pixels" and color["values"][:3] == [48, 32, depth]
        assert prem == premultiplied and mask["tag"] == "Some"
        samples = binary(mask["values"][0])
        assert len(samples) == 2 * limit and hashlib.sha256(samples).hexdigest() == digest, name
        assert request(command, "decode_image_alpha", data, limit - 1) == "OutputLimit"

    data = (fixtures / "avif-alpha-idat32.avif").read_bytes()
    aux = data.index(b"auxl")
    prem = data.index(b"prem")
    spatial = data.rindex(b"ispe")
    reference = data[aux - 4:prem - 4]
    duplicate = bytearray(data[:prem - 4] + reference + data[prem - 4:])
    for tag in (b"meta", b"iref"):
        size_at = data.index(tag) - 4
        size = int.from_bytes(data[size_at:size_at + 4], "big")
        duplicate[size_at:size_at + 4] = uint(size + len(reference))
    for broken in (
        bytes(duplicate),
        data[:aux] + b"free" + data[aux + 4:],
        data[:aux + 8] + uint(2, size=2) + data[aux + 10:],
        data[:prem + 10] + uint(65544) + data[prem + 14:],
        data[:spatial + 8] + uint(47) + data[spatial + 12:],
    ):
        assert request(command, "image_photo", broken, len(broken)) == refused("Malformed")
        assert request(command, "decode_image_alpha", broken, limit) == "Invalid"

    opaque = (fixtures / "testsrc.avif").read_bytes()
    primary = ok(request(command, "image", opaque, len(opaque)), "Coded")
    assert ok(request(command, "image_photo", opaque, len(opaque)), "Items") == [variant("Coded", *primary), "None", False]
    assert request(command, "decode_image_alpha", opaque, 32 * 24) == variant(
        "Raster", request(command, "decode_image", opaque, 32 * 24), "None", False)
    assert request(command, "decode_image_alpha", opaque, -1) == "Invalid"
    assert request(command, "image_photo", opaque, -1) == refused("Malformed")


def variant(tag, *values):
    return {"tag": tag, "values": list(values)}


def reduced_sequence(profile, depth, mono, full_range, subsampled):
    return [profile, True, True, variant("Dimensions", 32, 24, 5, 5), "\0" * 6, "None",
            variant("Coding", -1, 3, 0, 0, 2, 2, 0, 2, False),
            variant("Channels", depth, mono, full_range, subsampled, subsampled, 0, 2, 2, 2, False)]


def bitstream(fields):
    bits = "".join(f"{value:0{width}b}" for value, width in fields)
    bits += "0" * (-len(bits) % 8)
    return int(bits, 2).to_bytes(len(bits) // 8, "big")


def grid(cols, rows, cb, rb, x, y, update, size, regular):
    return variant("Grid", cols, rows, cb, rb, uint(*x, size=2).decode(),
                   uint(*y, size=2).decode(), update, size, regular)


def frame_tests(command):
    # FFmpeg trace_headers reports base_q_idx beginning four bits into the
    # frame OBU payload. The same payload has one 64x64 superblock.
    still = (fixtures / "testsrc.avif").read_bytes()[289:]
    frame = ok(request(command, "key_frame", still), "Key")
    assert frame == [variant("Raster", 32, 24, 32, 32, 24, 8), variant("Tools", 0, 0, False, True, False, False),
                     grid(1, 1, 0, 0, [0, 8], [0, 6], 0, 0, True), 4]

    # From the first AV1/WebM packet. Keep the prefix through the tile
    # layout and adjust the OBU payload length to the retained bytes.
    sequence = bytes.fromhex("0a0a0000000227ee6d7c8020")
    payload = bytes.fromhex("1000b3")
    frame = ok(request(command, "key_frame", sequence + bytes((50, len(payload))) + payload), "Key")
    assert frame == [variant("Raster", 32, 24, 32, 32, 24, 8), variant("Tools", 0, 0, False, False, False, False),
                     grid(1, 1, 0, 0, [0, 8], [0, 6], 0, 0, True), 17]
    assert request(command, "key_frame", sequence) == refused("Missing")
    assert request(command, "key_frame", sequence + b"\x32\x00") == refused("Malformed")
    assert request(command, "key_frame", sequence + b"\x32\x01\x80") == refused("Unsupported")
    assert request(command, "key_frame", sequence + b"\x32\x02\x10") == refused("Malformed")

    # libaom -tiles 2x2. FFmpeg reports context-update tile 0 and
    # two-byte tile sizes. The bottom row is one superblock shorter.
    tiled = bytes.fromhex("0a07181dffefda00803203468600")
    assert ok(request(command, "key_frame", tiled), "Key") == [
        variant("Raster", 256, 192, 256, 256, 192, 8), variant("Tools", 0, 0, False, True, True, False),
        grid(2, 2, 1, 1, [0, 32, 64], [0, 32, 48], 0, 2, True), 14,
    ]

    # Explicit layout with column widths [1, 3] and row height [3] in
    # superblocks, using both branches of the nonsymmetric code.
    fields = [(0, 1), (0, 2), (3, 2), (3, 2), (1, 1), (1, 2)]
    expected = grid(2, 1, 1, 0, [0, 16, 64], [0, 48], 1, 2, False)
    assert request(command, "tiles", bitstream(fields), 256, 192, False) == variant("Tiles", expected, 10)
    assert request(command, "tiles", bitstream(fields)[:1], 256, 192, False) == "Invalid"
    assert request(command, "tiles", b"\x80", 0, 192, False) == "Invalid"
    fields = [(1, 1), (1, 1), (1, 1), (2, 2), (3, 2)]
    expected = grid(2, 2, 1, 1, [0, 32, 64], [0, 32, 48], 2, 4, True)
    assert request(command, "tiles", bitstream(fields), 256, 192, True) == variant("Tiles", expected, 7)
    assert request(command, "tiles", b"\xf8", 192, 64, False) == "Invalid"

    sequence_fields = [(0, 3), (1, 1), (1, 1), (0, 5), (7, 4), (7, 4),
                       (127, 8), (127, 8), (3, 3), (4, 3), (0, 8), (1, 1)]
    frame_fields = [(1, 1), (1, 1), (0, 1), (1, 1), (7, 3), (1, 1),
                    (79, 16), (49, 16), (1, 1), (0, 1)]
    sequence = bitstream(sequence_fields)
    payload = bitstream(frame_fields)
    coded = bytes((10, len(sequence))) + sequence + bytes((50, len(payload))) + payload
    assert ok(request(command, "key_frame", coded), "Key") == [
        variant("Raster", 64, 128, 128, 80, 50, 16), variant("Tools", 0, 0, True, True, True, False),
        grid(1, 1, 0, 0, [0, 16], [0, 32], 0, 0, True), 42,
    ]
    payload = bitstream(frame_fields + [(0, 13)])
    coded = bytes((10, len(sequence))) + sequence + bytes((50, len(payload))) + payload
    _, _, segments, all_lossless = ok(request(command, "quantized_frame", coded), "Key")
    assert segments == variant("Coding", "Disabled", variant("Steps", 0, 0, False), "\1" * 8, True, 55)
    assert not all_lossless


def quantization_tests(command):
    still = (fixtures / "testsrc.avif").read_bytes()[289:]
    header, quant, segments, all_lossless = ok(request(command, "quantized_frame", still), "Key")
    assert header["values"][-1] == 4
    assert quant == variant("Values", 152, variant("Delta", 0, 0, 0, 0, 0), "None")
    assert segments == variant("Coding", "Disabled", variant("Steps", 0, 0, False), "\0" * 8, False, 18)
    assert not all_lossless
    assert request(command, "quantized_frame", still[:8] + b"\x32\x01" + still[11:12]) == refused("Malformed")

    # Monochrome AVIF generated by libaom with lossless=1. FFmpeg
    # reports base_q_idx 0, no chroma deltas, and segmentation disabled.
    mono = bytes.fromhex("0a0518113f769532021000")
    _, quant, segments, all_lossless = ok(request(command, "quantized_frame", mono), "Key")
    assert quant == variant("Values", 0, variant("Delta", 0, 0, 0, 0, 0), "None")
    assert segments == variant("Coding", "Disabled", variant("Steps", 0, 0, False), "\1" * 8, True, 15)
    assert all_lossless

    # Signed 7-bit deltas cover both ends of the range and independent
    # chroma matrices. Start after three unrelated bits.
    fields = [(5, 3), (103, 8), (1, 1), (64, 7), (1, 1),
              (1, 1), (63, 7), (0, 1), (1, 1), (127, 7), (1, 1), (1, 7),
              (1, 1), (5, 4), (8, 4), (12, 4)]
    coded = bitstream(fields)
    quant = variant("Values", 103, variant("Delta", -64, 63, 0, -1, 1), variant("Levels", 5, 8, 12))
    assert request(command, "quantizer", coded, 3, False, True) == variant("Quantized", quant, 58)
    assert request(command, "quantizer", coded[:-1], 3, False, True) == "Invalid"
    fields = [(0, 8), (0, 1), (0, 1), (1, 1), (62, 7), (0, 1), (1, 1), (3, 4), (6, 4), (9, 4)]
    quant = variant("Values", 0, variant("Delta", 0, 62, 0, 62, 0), variant("Levels", 3, 6, 9))
    assert request(command, "quantizer", bitstream(fields), 0, False, True) == variant("Quantized", quant, 32)
    fields = [(128, 8), (0, 1), (1, 1), (4, 4), (9, 4)]
    quant = variant("Values", 128, variant("Delta", 0, 0, 0, 0, 0), variant("Levels", 4, 9, 9))
    assert request(command, "quantizer", bitstream(fields), 0, True, False) == variant("Quantized", quant, 18)

    fields = [(1, 1)]
    feature_data = {0: (256, 9, -255), 1: (64, 7, -63), 5: (7, 3, 7), 63: (0, 0, 0)}
    expected_features = bytearray()
    for i in range(64):
        fields.append((int(i in feature_data), 1))
        if i in feature_data:
            value, width, clipped = feature_data[i]
            if width:
                fields.append((value, width))
            expected_features += b"\1" + clipped.to_bytes(2, "big", signed=True)
        else:
            expected_features += bytes(3)
    fields += [(1, 1), (1, 2), (1, 1), (2, 2), (1, 1)]
    coded = bitstream(fields)
    parameters, = request(command, "segment_parameters", coded, 0, 16, True, False)["values"]
    segmentation, deltas, flags, coded_lossless, pos = parameters["values"]
    assert segmentation["tag"] == "Features"
    stored, last, pre_skip = segmentation["values"]
    assert binary(stored) == expected_features
    assert (last, pre_skip) == (7, True)
    assert deltas == variant("Steps", 2, 4, True)
    assert (flags, coded_lossless, pos) == ("\1" + "\0" * 7, False, 91)
    assert request(command, "segment_parameters", coded[:-1], 0, 16, True, False) == "Invalid"
    assert request(command, "segment_parameters", b"\x70", 0, 12, False, True) == variant(
        "Settings", variant("Coding", "Disabled", variant("Steps", 8, 0, False), "\0" * 8, False, 4))
    assert request(command, "segment_parameters", b"\0", 0, 0, True, False) == variant(
        "Settings", variant("Coding", "Disabled", variant("Steps", 0, 0, False), "\1" * 8, True, 1))


def filter_tests(command):
    still = (fixtures / "testsrc.avif").read_bytes()[289:]
    _, loop, cdef, restored, tx, grain, bit_end = ok(request(command, "complete_frame", still), "Key")
    default_deltas = bytes((1, 0, 0, 0, 255, 0, 255, 255, 0, 0))
    assert loop["values"][:6] == [8, 8, 8, 0, 0, True]
    assert binary(loop["values"][6]) == default_deltas
    assert cdef == variant("Strengths", 5, 0, "\x0b\x02\x0b\x02")
    assert (restored, tx, grain, bit_end) == ("None", variant("Mode", 2, False), "None", 65)
    payload = still[11:]
    assert request(command, "tile_offset", payload, bit_end) == 9
    assert request(command, "tile_offset", payload[:8], bit_end) == -1
    assert request(command, "tile_offset", payload[:8] + b"\x01", bit_end) == -1
    mono = bytes.fromhex("0a0518113f769532021000")
    _, loop, cdef, restored, tx, grain, bit_end = ok(request(command, "complete_frame", mono), "Key")
    assert loop["values"][:6] == [0, 0, 0, 0, 0, False]
    assert (cdef, restored, tx, grain, bit_end) == (
        variant("Strengths", 3, 0, "\0" * 4), "None", variant("Mode", 0, False), "None", 16)

    fields = [(7, 6), (0, 6), (5, 6), (2, 6), (3, 3), (1, 1), (1, 1)]
    fields += [(1, 1), (64, 7)] + [(0, 1)] * 8 + [(1, 1), (63, 7)]
    fields += [(2, 2), (1, 2), (31, 6), (32, 6), (1, 6), (62, 6)]
    fields += [(2, 2), (1, 2), (3, 2), (1, 1), (1, 1), (1, 1)]
    coded = bitstream(fields)
    filters = request(command, "filters", coded, False, True, False, False, False, False)
    loop, cdef, restored, bit_end = filters["values"]
    assert filters["tag"] == "Filters"
    assert loop["values"][:6] == [7, 0, 5, 2, 3, True]
    assert binary(loop["values"][6]) == bytes((192, 0, 0, 0, 255, 0, 255, 255, 0, 63))
    assert cdef == variant("Strengths", 5, 1, "\x07\x04\x08\x00\x00\x01\x0f\x02")
    assert (restored, bit_end) == (variant("Units", 2, 1, 3, 256, 128), 90)
    assert request(command, "filters", coded[:-1], False, True, False, False, False, False) == "Invalid"
    filters = request(command, "filters", b"\x80", True, True, True, True, True, False)
    assert filters["values"][-2:] == [variant("Units", 2, 0, 0, 128, 128), 3]

    # AVIF encoded with libaom film-grain-test=1, keeping the complete
    # uncompressed header identified by FFmpeg trace_headers.
    sequence = bytes.fromhex("0a0618113f768060")
    payload = bytes.fromhex(
        "180010408145175d6c2bf8400066208640a680c2a0e2210e014a418661c64202c23ea27ac2cae102000288038b078"
        "d0b510d3410d5151a12200038c070a084c0a0d0d8c0f4e112e15361d01008d01010069c8ab009ba501009f010100"
        "b92cc500b50f4f0100a3010100c33ecf00c11a391ef8012e5c01b20"
    )
    coded = sequence + bytes((50, len(payload))) + payload
    _, _, _, _, _, grain, bit_end = ok(request(command, "complete_frame", coded), "Key")
    assert grain["tag"] == "Model"
    seed, curve, taps, u, v, overlap, restricted = grain["values"]
    assert seed == 45231 and restricted
    assert curve["tag"] == "Scaling" and taps["tag"] == "Taps"
    luma, cb, cr, from_luma, scale = curve["values"]
    assert (len(binary(luma)), len(binary(cb)), len(binary(cr)), from_luma, scale) == (28, 16, 18, False, 11)
    y, u_coeff, v_coeff, lag, shift, grain_scale = taps["values"]
    assert (len(binary(y)), len(binary(u_coeff)), len(binary(v_coeff)), lag, shift, grain_scale) == (12, 13, 13, 2, 8, 0)
    assert (u, v, overlap) == (variant("Mix", 247, 192, 18), variant("Mix", 229, 192, 54), False)
    assert bit_end == 955 and request(command, "tile_offset", payload, bit_end) == 120
    assert request(command, "complete_frame", sequence + bytes((50, len(payload) - 1)) + payload[:-1]) == refused("Malformed")
    assert request(command, "film_grain", b"\0", True, False, True) == variant("Grain", "None", 1)
    repeated = bitstream([(1, 1), (7, 16), (2, 4), (7, 8), (120, 8), (7, 8), (130, 8)])
    assert request(command, "film_grain", repeated, True, False, True) == "Invalid"


def tile_group_tests(command):
    # FFmpeg/libaom 256x192 AVIF with a 2x2 tile layout. trace_headers
    # identifies the embedded group at byte 23, with two-byte size fields.
    content = (fixtures / "tiled.avif").read_bytes()
    raw = content[289:]
    assert len(raw) == 1678 and content[285:289] == b"mdat"
    picture = request(command, "picture", raw)["values"][0]
    header, count, packed = picture["values"]
    assert count == 4 and header["values"][-1] == 87
    starts = (26, 611, 1050, 1110)
    lengths = (583, 437, 60, 568)
    hashes = (
        "f64b81f547a3b970e2cb254c54d7309bca4ef6f793fef23e35ac634c24465df7",
        "10ec5a1936b3adb333cef857ce22e091acbc67c6bf1b38bfe4189029130b667f",
        "ba746dadb9f7beaa4bcb7c5bc94ca52112bb3ec0654e18184f15d7c3b9973b3d",
        "e08c21ef6de29c13a967592f11adf1646cdbff425ce8a00dec3a105bd9fede81",
    )
    assert binary(packed) == b"".join(
        offset.to_bytes(8, "little") for start, length in zip(starts, lengths) for offset in (start, start + length))
    for i, (length, digest) in enumerate(zip(lengths, hashes)):
        tile, = ok(request(command, "tile", raw, picture, i, length), "Tile")
        assert hashlib.sha256(binary(tile)).hexdigest() == digest
        assert request(command, "tile", raw, picture, i, length - 1) == refused("OutputLimit")
    assert request(command, "tile", raw, picture, 4, 999) == refused("Missing")

    # Split the same uncompressed header into its own OBU, replacing
    # alignment bits with the trailing marker. The test tile groups have
    # explicit ranges and opaque tile byte strings.
    seq, prefix = raw[:9], raw[12:23]
    standalone = seq + b"\x1a\x0b" + prefix[:-1] + bytes((prefix[-1] | 1,))
    first = b"\x22\x06\x88\x00\x00abc"
    padding = b"\x7a\x01\x80"
    last = b"\x22\x06\xd8\x00\x00def"
    split = standalone + first + padding + last
    picture = request(command, "picture", split)["values"][0]
    assert picture["values"][1] == 4
    for i, data in enumerate((b"a", b"bc", b"d", b"ef")):
        tile, = ok(request(command, "tile", split, picture, i, len(data)), "Tile")
        assert binary(tile) == data

    bad_streams = (
        raw[:23] + b"\x80" + raw[24:],  # embedded groups cannot signal a range
        raw[:24] + b"\xff\xff" + raw[26:],  # size exceeds the OBU
        standalone[:-1] + prefix[-1:] + first + last,  # missing Frame Header trailing marker
        standalone + first,  # missing final group
        standalone + last,  # gap at the start
        standalone + first + first,  # overlapping groups
        standalone + first + b"\x22\x06\xc8\x00\x00def",  # end precedes the start
        standalone + first + b"\x22\x06\xd9\x00\x00def",  # nonzero group alignment
        standalone + b"\x26\x20" + first[1:] + last,  # different temporal layer
        standalone + b"\x22\x04\x88\x00\x00a",  # empty final tile
    )
    for data in bad_streams:
        assert request(command, "picture", data) == refused("Malformed"), data[:32].hex()

    for size in (1, 3, 4):
        fields = bytearray(prefix)
        fields[1] = (fields[1] & ~12) | ((size - 1) << 2)
        fields[-1] |= 1
        standalone = seq + b"\x1a\x0b" + fields
        group = b"\x00" + (0).to_bytes(size, "little") + b"a" + (1).to_bytes(size, "little") + b"bc"
        group += (2).to_bytes(size, "little") + b"def" + b"ghij"
        data = standalone + bytes((34, len(group))) + group
        picture = request(command, "picture", data)["values"][0]
        for i, wanted in enumerate((b"a", b"bc", b"def", b"ghij")):
            tile, = ok(request(command, "tile", data, picture, i, 4), "Tile")
            assert binary(tile) == wanted

    content = (fixtures / "testsrc.avif").read_bytes()
    raw = content[289:]
    picture = request(command, "picture", raw)["values"][0]
    assert picture["values"][1] == 1
    tile, = ok(request(command, "tile", raw, picture, 0, len(raw)), "Tile")
    assert binary(tile) == raw[20:]


def av1_tests(command):
    # Sequence OBUs extracted from libaom AVIF images. FFmpeg trace_headers
    # supplies the profile, chroma and coding metadata independently.
    for coded, profile, depth, mono, full_range, subsampled in (
        ("0a0518113f7695", 0, 8, True, True, True),
        ("0a0618113f76a020", 0, 10, False, False, True),
        ("0a0538113f7681", 1, 8, False, False, False),
        ("0a0658113f76b020", 2, 12, False, False, False),
    ):
        assert ok(request(command, "sequence", bytes.fromhex(coded)), "Sequence") == reduced_sequence(
            profile, depth, mono, full_range, subsampled)

    # First two OBUs of the AV1/WebM fixture, demuxed by FFmpeg.
    video = bytes.fromhex("12000a0a0000000227ee6d7c8020")
    sequence = ok(request(command, "sequence", video), "Sequence")
    assert sequence == [0, False, False, variant("Dimensions", 32, 24, 5, 5), "\0" * 6, "None",
                        variant("Coding", -1, 3, 13, 1, 2, 2, 7, 2, False),
                        variant("Channels", 8, False, False, True, True, 0, 2, 2, 2, False)]
    assert request(command, "obu", video, 0) == variant("Payload", 2, 0, 0, 2, 2, True)
    assert request(command, "obu", video, 2) == variant("Payload", 1, 0, 0, 4, 14, True)
    assert request(command, "obu", video, 14) == "End"
    assert request(command, "obu", b"\x34\x70abc", 0) == variant("Payload", 6, 3, 2, 2, 5, False)
    for malformed in (b"\x8a\x00", b"\x0b\x00", b"\x0e", b"\x0e\x01\x00", b"\x0a\x02x",
                      b"\x0a" + b"\x80" * 8, bytes.fromhex("0a8080808010")):
        assert request(command, "obu", malformed, 0) == "Invalid"
    assert request(command, "obu", video, -1) == "Invalid"
    assert request(command, "sequence", video[:2]) == refused("Missing")
    assert request(command, "sequence", video[:-1]) == refused("Malformed")
    assert request(command, "sequence", video[:-1] + b"\x21") == refused("Malformed")

    fields = [
        (0, 5), (1, 1), (1000, 32), (30000, 32), (1, 1), (3, 3),  # timing, UVLC(2)
        (1, 1), (3, 5), (100, 32), (5, 5), (6, 5),  # decoder model
        (1, 1), (1, 5),  # initial display delay and two operating points
        (0, 12), (8, 5), (1, 1), (1, 1), (2, 4), (3, 4), (0, 1), (1, 1), (7, 4),
        (257, 12), (1, 5), (0, 1), (0, 1),
        (4, 4), (4, 4), (31, 5), (23, 5), (1, 1), (14, 7),  # dimensions and frame ID
        (3, 3), (1, 5), (3, 2), (1, 2), (1, 1), (7, 3), (5, 3),
        (0, 1), (0, 1), (1, 1), (9, 8), (16, 8), (9, 8), (1, 1), (2, 2), (1, 1), (1, 1),
        (1, 1),  # trailing one bit
    ]
    body = bitstream(fields)
    result = ok(request(command, "sequence", bytes((10, len(body))) + body), "Sequence")
    assert result[:4] == [0, False, False, variant("Dimensions", 32, 24, 5, 5)]
    assert binary(result[4]) == bytes((0, 0, 8, 1, 8, 1, 1, 1, 1, 0, 0, 0))
    assert result[5:] == [variant("Clock", 1000, 30000, 3, 4, 100, 6, 7),
                          variant("Coding", 14, 3, 1, 3, 1, 2, 8, 5, True),
                          variant("Channels", 8, False, True, True, True, 2, 9, 16, 9, True)]
    # A standalone Frame Header OBU inherits the decoder model and frame
    # identifier width from the sequence and overrides the dimensions.
    key = bitstream([(1, 4), (1, 1), (0, 1), (9, 10), (1, 1), (21, 8), (1, 1), (37, 6),
                     (19, 5), (15, 5), (0, 1), (0, 1), (0, 1), (1, 1)])
    coded = bytes((10, len(body))) + body + bytes((26, len(key))) + key
    assert ok(request(command, "key_frame", coded), "Key") == [
        variant("Raster", 20, 16, 20, 20, 16, 8), variant("Tools", 9, 21, True, True, True, False),
        grid(1, 1, 0, 0, [0, 6], [0, 4], 0, 0, True), 46,
    ]


def entropy_bits(content):
    return "".join(f"{byte:08b}" for byte in content)


def reference_symbol(source, state, cdf, update):
    # Section 8.2.6 uses a bulk XOR refill. The Amber implementation
    # renormalizes one complemented bit at a time.
    span, value, position = state
    n = len(cdf) - 1
    high = span
    for symbol in range(n):
        low = ((span >> 8) * ((32768 - cdf[symbol]) >> 6) >> 1) + 4 * (n - symbol - 1)
        if value >= low:
            break
        high = low
    span = high - low
    extra = 16 - span.bit_length()
    available = source[position:position + extra].ljust(extra, "0")
    added = int(available or "0", 2)
    state = span << extra, added ^ (((value - low + 1) << extra) - 1), position + extra
    if update:
        rate = 3 + (cdf[n] > 15) + (cdf[n] > 31) + min(n.bit_length() - 1, 2)
        cdf = [p - (p >> rate) if i < symbol else p + ((32768 - p) >> rate)
               for i, p in enumerate(cdf[:n - 1])] + [32768, min(cdf[n] + 1, 32)]
    return symbol, state, cdf


def state_values(result, content):
    assert result["tag"] == "State", result
    data, *state = result["values"]
    assert binary(data) == content
    return tuple(state)


def entropy_tests(command):
    assert request(command, "entropy_open", b"") == "Invalid"
    for data, valid in ((b"\x80", True), (b"\x81", False), (b"\0", False), (b"\x80\0", True)):
        state = request(command, "entropy_open", data)
        assert state_values(state, data) == (32768, 32767 ^ int(entropy_bits(data)[:15].ljust(15, "0"), 2), 15)
        assert request(command, "entropy_finish", b"", state) is valid
    for data, valid in ((b"\x08", True), (b"\x09", False)):
        state = request(command, "entropy_open", data)
        value, state = request(command, "entropy_literal", b"", state, 4)["values"]
        assert value == 0 and state_values(state, data)[2] == 19
        assert request(command, "entropy_finish", b"", state) is valid
    invalid_state = variant("State", "\0", 32767, 0, 15)
    assert request(command, "entropy_literal", b"", invalid_state, 0) == "Invalid"
    state = request(command, "entropy_open", b"\xff")
    assert request(command, "entropy_literal", b"", state, 32) == "Invalid"
    assert request(command, "entropy_literal", b"", state, -1) == "Invalid"
    for cdf in (b"\0" * 5, uint(20000, 19000, 32768, 0, size=2), uint(20000, 30000, 0, size=2),
                uint(19000, 32768, 33, size=2)):
        assert request(command, "entropy_symbol", b"", state, {"bytes": cdf.hex()}, True) == "Invalid"

    content = hashlib.shake_128(b"AV1 arithmetic decoder").digest(64)
    source = entropy_bits(content)
    initial = (32768, 32767 ^ int(source[:15], 2), 15)
    reference = initial
    decoder = request(command, "entropy_open", content)
    assert state_values(decoder, content) == initial
    for count, observations, repetitions in ((2, 14, 4), (3, 30, 5), (4, 0, 7), (16, 31, 5)):
        cdf = [32768 * i // count for i in range(1, count + 1)] + [observations]
        for i in range(repetitions):
            update = i != 0
            encoded = uint(*cdf, size=2)
            expected, reference, cdf = reference_symbol(source, reference, cdf, update)
            result = request(command, "entropy_symbol", b"", decoder, {"bytes": encoded.hex()}, update)
            symbol, decoder, packed = result["values"]
            assert result["tag"] == "Read" and symbol == expected
            assert state_values(decoder, content) == reference
            assert binary(packed) == uint(*cdf, size=2)

    expected = 0
    for _ in range(24):
        bit, reference, _ = reference_symbol(source, reference, [16384, 32768, 0], False)
        expected = 2 * expected + bit
    value, decoder = request(command, "entropy_literal", b"", decoder, 24)["values"]
    assert value == expected and state_values(decoder, content) == reference

    # Read the first partition symbol of each real 64x64-root tile.
    raw = (fixtures / "tiled.avif").read_bytes()[289:]
    defaults = request(command, "partition_defaults", b"")
    partition = [20137, 21547, 23078, 29566, 29837, 30261, 30524, 30892, 31724, 32768, 0]
    model = binary(defaults)
    assert len(model) == 376 and model[216:238] == uint(*partition, size=2)
    for first, length in ((26, 583), (611, 437), (1050, 60), (1110, 568)):
        tile = raw[first:first + length]
        data = entropy_bits(tile)
        initial = (32768, 32767 ^ int(data[:15], 2), 15)
        decoder = request(command, "entropy_open", tile)
        expected, state, adapted = reference_symbol(data, initial, partition, True)
        result = request(command, "partition", b"", decoder, defaults, 64, 0, True, True, True)
        symbol, next_decoder, packed = result["values"]
        assert result["tag"] == "Partition" and symbol == expected
        assert state_values(next_decoder, tile) == state
        assert binary(packed) == model[:216] + uint(*adapted, size=2) + model[238:]

        for right, indices in ((True, (2, 3, 4, 6, 7, 9)), (False, (1, 3, 4, 5, 6, 8))):
            split = sum(partition[i] - partition[i - 1] for i in indices)
            bit, state, _ = reference_symbol(data, initial, [32768 - split, 32768, 0], False)
            choice = request(command, "partition", b"", decoder, defaults, 64, 0, right, not right, True)
            assert choice["values"][0] == (3 if bit else 1 if right else 2)
            assert state_values(choice["values"][1], tile) == state
            assert binary(choice["values"][2]) == model
        assert request(command, "partition", b"", decoder, defaults, 64, 0, False, False, True) == variant(
            "Partition", 3, decoder, defaults)


def superblock_tests(command):
    model = request(command, "partition_defaults", b"")
    tables = binary(model)
    edge = "\0" * 32
    tile = b"\0" * 8
    # With no further subdivisions, each shape must yield its leaves in
    # syntax order. Feed an updated entropy state back between leaves.
    shapes = {
        0: [(0, 0, 16, 16)],
        1: [(0, 0, 16, 8), (0, 8, 16, 8)],
        2: [(0, 0, 8, 16), (8, 0, 8, 16)],
        4: [(0, 0, 8, 8), (8, 0, 8, 8), (0, 8, 16, 8)],
        5: [(0, 0, 16, 8), (0, 8, 8, 8), (8, 8, 8, 8)],
        6: [(0, 0, 8, 8), (0, 8, 8, 8), (8, 0, 8, 16)],
        7: [(0, 0, 8, 16), (8, 0, 8, 8), (8, 8, 8, 8)],
        8: [(0, y, 16, 4) for y in (0, 4, 8, 12)],
        9: [(x, 0, 4, 16) for x in (0, 4, 8, 12)],
    }
    above = "\x08" + edge[1:]
    left = above
    cdf = [int.from_bytes(tables[i:i + 2], "big") for i in range(282, 304, 2)]  # width 64, context 3
    for shape, expected in shapes.items():
        cut = ((32768 - cdf[shape]) // 64) * 64 + 4 * (9 - shape)
        state = variant("State", tile.decode(), 32768, cut, 15)
        cursor = request(command, "blocks_open", b"", 16, 16, 16, above, left, model, True)
        _, expected_state, adapted = reference_symbol(entropy_bits(tile), (32768, cut, 15), cdf, True)
        for i, position in enumerate(expected):
            step = request(command, "block_next", b"", cursor, state)
            assert step["tag"] == "Block" and tuple(step["values"][:4]) == position
            decoder, cursor = step["values"][4:]
            assert state_values(decoder, tile) == expected_state
            _, state = request(command, "entropy_literal", b"", decoder, 1)["values"]
            expected_state = state_values(state, tile)
        end = request(command, "block_next", b"", cursor, state)
        assert end["tag"] == "End"
        ah, lw, packed = end["values"]
        assert binary(packed) == tables[:282] + uint(*adapted, size=2) + tables[304:]
        for x in range(16):
            below = max((p for p in expected if p[0] <= x < p[0] + p[2]), key=lambda p: p[1])
            assert ord(ah[x]) == below[2]
        for y in range(16):
            rightmost = max((p for p in expected if p[1] <= y < p[1] + p[3]), key=lambda p: p[0])
            assert ord(lw[y]) == rightmost[3]

    # A cropped 8x8 corner forces splits down the top-left branch
    # without reading the out-of-frame nodes.
    cursor = request(command, "blocks_open", b"", 16, 2, 2, edge, edge, model, False)
    state = variant("State", tile.decode(), 32768, 0, 15)
    step = request(command, "block_next", b"", cursor, state)
    assert step["tag"] == "Block" and step["values"][:4] == [0, 0, 1, 1]
    for x, y in ((1, 0), (0, 1), (1, 1)):
        step = request(command, "block_next", b"", step["values"][5], step["values"][4])
        assert step["tag"] == "Block" and step["values"][:4] == [x, y, 1, 1]
    assert request(command, "block_next", b"", step["values"][5], step["values"][4])["tag"] == "End"


def first_tile_block_tests(command):
    # For the first leaf of a tile, neither neighbor is available at
    # any depth. Run an independent leftmost descent on the tile bytes.
    model = binary(request(command, "partition_defaults", b""))
    tables = {16: (216, 22), 8: (128, 22), 4: (40, 22), 2: (0, 10)}
    tiled = (fixtures / "tiled.avif").read_bytes()[289:]
    still = (fixtures / "testsrc.avif").read_bytes()[289:]
    tiles = ((26, 583, 0, 0), (611, 437, 32, 0), (1050, 60, 0, 32), (1110, 568, 32, 32))
    cases = [(tiled, ordinal, *tile, 16, 16) for ordinal, tile in enumerate(tiles)]
    cases.append((still, 0, 20, len(still) - 20, 0, 0, 8, 6))
    for raw, ordinal, start, length, x, y, cols, rows in cases:
        picture = request(command, "picture", raw)["values"][0]
        raw_tile = raw[start:start + length]
        source = entropy_bits(raw_tile)
        ref = (32768, 32767 ^ int(source[:15], 2), 15)
        width = 16
        while width > 1:
            has_cols, has_rows = width // 2 < cols, width // 2 < rows
            if not (has_cols or has_rows):
                shape = 3
            else:
                index, size = tables[width]
                cdf = [int.from_bytes(model[i:i + 2], "big") for i in range(index, index + size, 2)]
                if has_cols and has_rows:
                    shape, ref, _ = reference_symbol(source, ref, cdf, True)
                else:
                    indices = (2, 3, 4, 6, 7, 9) if has_cols else (1, 3, 4, 5, 6, 8)
                    split = sum(cdf[i] - cdf[i - 1] for i in indices)
                    bit, ref, _ = reference_symbol(source, ref, [32768 - split, 32768, 0], False)
                    shape = 3 if bit else 1 if has_cols else 2
            if shape != 3:
                break
            width //= 2
        else:
            shape = 0
        factor = {0: (1, 1), 1: (1, 2), 2: (2, 1), 4: (2, 2), 5: (1, 2), 6: (2, 2),
                  7: (2, 1), 8: (1, 4), 9: (4, 1)}[shape]
        col, row, decoder, cursor = ok(request(command, "tile_start", raw, picture, ordinal, length), "Superblock")
        assert (col, row) == (x, y)
        leaf = request(command, "block_next", b"", cursor, decoder)
        assert leaf["tag"] == "Block" and leaf["values"][:4] == [0, 0, width // factor[0], width // factor[1]]
        assert state_values(leaf["values"][4], raw_tile) == ref
        assert request(command, "tile_start", raw, picture, ordinal, length - 1) == refused("OutputLimit")


def reference_intra(content, state, tables, width, height, screen, bits, has_chroma, update=True):
    source = entropy_bits(content)
    model = bytearray(tables)
    block_sizes = [(1, 1), (1, 2), (2, 1), (2, 2), (2, 4), (4, 2), (4, 4), (4, 8), (8, 4),
                   (8, 8), (8, 16), (16, 8), (16, 16), (16, 32), (32, 16), (32, 32),
                   (1, 4), (4, 1), (2, 8), (8, 2), (4, 16), (16, 4)]
    shape = block_sizes.index((width, height))

    def read(offset, count):
        nonlocal state
        size = 2 * (count + 1)
        cdf = [int.from_bytes(model[i:i + 2], "big") for i in range(offset, offset + size, 2)]
        value, state, updated = reference_symbol(source, state, cdf, update)
        model[offset:offset + size] = uint(*updated, size=2)
        return value

    def angle(mode):
        return read(1472 + 16 * (mode - 1), 7) - 3 if shape >= 3 and 1 <= mode <= 8 else 0

    skip = bool(read(0, 2))
    index = -1
    if not skip and bits >= 0:
        index = 0
        for _ in range(bits):
            bit, state, _ = reference_symbol(source, state, [16384, 32768, 0], False)
            index = 2 * index + bit
    y = read(18, 13)
    ya = angle(y)
    uv, uva, u, v = -1, 0, 0, 0
    if has_chroma:
        cfl = max(width, height) <= 8
        uv = read(1082 + 30 * y, 14) if cfl else read(718 + 28 * y, 13)
        if uv == 13:
            signs = 1 + read(1600, 8)
            us, vs = divmod(signs, 3)
            if us:
                u = (1 + read(1618 + 34 * (3 * (us - 1) + vs), 16)) * (-1 if us == 1 else 1)
            if vs:
                v = (1 + read(1618 + 34 * (3 * (vs - 1) + us), 16)) * (-1 if vs == 1 else 1)
        else:
            uva = angle(uv)
    if screen and shape >= 3 and max(width, height) <= 16:
        area = width.bit_length() + height.bit_length() - 4
        if (y == 0 and read(1822 + 18 * area, 2)) or (uv == 0 and read(1948, 2)):
            return None
    filtered = -1
    if y == 0 and max(width, height) <= 8 and read(1960 + 6 * shape, 2):
        filtered = read(2092, 5)
    return skip, index, [y, ya, uv, uva, u, v, filtered], state, bytes(model)


def assert_intra(result, expected, raw_tile):
    if expected is None:
        assert result == "Unsupported"
        return
    skip, index, modes, decoder, model = result["values"]
    assert result["tag"] == "Mode"
    assert [skip, index, modes] == [expected[0], expected[1], variant("Planes", *expected[2])]
    assert state_values(decoder, raw_tile) == expected[3]
    assert binary(model) == expected[4]


def intra_tests(command):
    defaults = request(command, "intra_defaults", b"")
    tables = binary(defaults)
    assert len(tables) == 2104
    observed = set()
    for case in range(40):
        content = hashlib.shake_128(b"av1-intra" + bytes((case,))).digest(48)
        source = entropy_bits(content)
        initial = (32768, 32767 ^ int(source[:15], 2), 15)
        decoder = variant("State", {"bytes": content.hex()}, *initial)
        expected = reference_intra(content, initial, tables, 2, 2, False, 2, True, bool(case % 2))
        actual = request(command, "intra_read", b"", decoder, defaults, variant("Shape", 2, 2, True, True),
                         variant("Context", 0, 0, 0, 0), variant("Settings", False, True, 2), bool(case % 2))
        assert_intra(actual, expected, content)
        observed.add(expected[2][2])
    assert 13 in observed  # CfL carries separate signed U and V alphas.


def first_intra_tests(command):
    tables = binary(request(command, "intra_defaults", b""))
    still = (fixtures / "testsrc.avif").read_bytes()[289:]
    tiled = (fixtures / "tiled.avif").read_bytes()[289:]
    cases = [(still, 0, 20, len(still) - 20, False, 0)]
    cases += [(tiled, i, start, length, True, 1) for i, (start, length) in
              enumerate(((26, 583), (611, 437), (1050, 60), (1110, 568)))]
    count = 0
    for raw, ordinal, start, length, screen, bits in cases:
        picture = request(command, "picture", raw)["values"][0]
        _, _, decoder, cursor = ok(request(command, "tile_start", raw, picture, ordinal, length), "Superblock")
        _, _, width, height, decoder, _ = request(command, "block_next", b"", cursor, decoder)["values"]
        tile = raw[start:start + length]
        state = state_values(decoder, tile)
        expected = reference_intra(tile, state, tables, width, height, screen, bits, width > 1 and height > 1)
        actual = request(command, "intra_first", raw, picture, decoder, width, height)
        assert_intra(actual, expected, tile)
        count += expected is not None
    assert count == 3  # The other two tiles signal palette prediction.


TRANSFORM_DIMENSIONS = [(1, 1), (2, 2), (4, 4), (8, 8), (16, 16), (1, 2), (2, 1), (2, 4), (4, 2),
                        (4, 8), (8, 4), (8, 16), (16, 8), (1, 4), (4, 1), (2, 8), (8, 2), (4, 16), (16, 4)]
BLOCK_DIMENSIONS = [(1, 1), (1, 2), (2, 1), (2, 2), (2, 4), (4, 2), (4, 4), (4, 8), (8, 4),
                    (8, 8), (8, 16), (16, 8), (16, 16), (16, 32), (32, 16), (32, 32),
                    (1, 4), (4, 1), (2, 8), (8, 2), (4, 16), (16, 4)]
MAXIMUM_TRANSFORM = (0, 5, 6, 1, 7, 8, 2, 9, 10, 3, 11, 12, 4, 4, 4, 4, 13, 14, 15, 16, 17, 18)
TRANSFORM_DEPTH = (0, 1, 1, 1, 2, 2, 2, 3, 3, 3, 4, 4, 4, 4, 4, 4, 2, 2, 3, 3, 4, 4)
SUBTRANSFORM = (0, 0, 1, 2, 3, 0, 0, 1, 1, 2, 2, 3, 3, 5, 6, 7, 8, 9, 10)


def reference_transform(tile, state, index, above, left, mode, lossless, update):
    defaults = ((19968, 32768, 0), (19968, 32768, 0), (24320, 32768, 0),
                (12272, 30172, 32768, 0), (12272, 30172, 32768, 0), (18677, 30848, 32768, 0),
                (12986, 15180, 32768, 0), (12986, 15180, 32768, 0), (24302, 25602, 32768, 0),
                (5782, 11475, 32768, 0), (5782, 11475, 32768, 0), (16803, 22759, 32768, 0))
    model = list(defaults)
    transform = MAXIMUM_TRANSFORM[index]
    if lossless or mode == 0:
        transform = 0
    elif mode == 2 and index != 0:
        w, h = TRANSFORM_DIMENSIONS[transform]
        row = (TRANSFORM_DEPTH[index] - 1) * 3 + (above >= w) + (left >= h)
        depth, state, model[row] = reference_symbol(entropy_bits(tile), state, model[row], update)
        for _ in range(depth):
            transform = SUBTRANSFORM[transform]
    return variant("Dimensions", transform, *TRANSFORM_DIMENSIONS[transform]), state, b"".join(uint(*v, size=2) for v in model)


def assert_transform(result, expected, tile):
    dims, decoder, model = result["values"]
    assert result["tag"] == "Selected" and dims == expected[0]
    assert state_values(decoder, tile) == expected[1]
    assert binary(model) == expected[2]
    return decoder


def transform_tests(command):
    defaults = request(command, "transform_defaults", b"")
    tile = hashlib.shake_128(b"av1 transform").digest(64)
    initial = (32768, 32767 ^ int(entropy_bits(tile)[:15], 2), 15)
    decoder = variant("State", {"bytes": tile.hex()}, *initial)
    for index, tx in enumerate(MAXIMUM_TRANSFORM):
        w, h = TRANSFORM_DIMENSIONS[tx]
        for above, left in ((0, 0), (w, 0), (w, h)):
            expected = reference_transform(tile, initial, index, above, left, 2, False, True)
            result = request(command, "transform_read", b"", decoder, defaults, index, above, left, 2, False, True)
            assert_transform(result, expected, tile)
    for mode, lossless in ((0, False), (1, False), (2, True)):
        expected = reference_transform(tile, initial, 14, 16, 16, mode, lossless, True)
        result = request(command, "transform_read", b"", decoder, defaults, 14, 16, 16, mode, lossless, True)
        assert_transform(result, expected, tile)
    for index, x, y, lossless, transform in ((15, False, False, False, 3), (15, True, True, False, 3),
                                             (20, False, False, False, 9), (21, False, False, False, 10),
                                             (20, True, True, True, 0)):
        result = request(command, "transform_chroma", b"", index, x, y, lossless)
        assert result == variant("Dimensions", transform, *TRANSFORM_DIMENSIONS[transform])
    assert request(command, "transform_chroma", b"", 2, False, True, False) == "Invalid"

    # The quantizer bands clamp the initial coefficient model to four tables.
    bands = ((0, 20, 31849), (21, 60, 30371), (61, 120, 29614), (121, 255, 26887))
    for low, high, first in bands:
        base = request(command, "coefficient_defaults", b"", low)
        assert request(command, "coefficient_defaults", b"", high) == base
        table = binary(base)
        assert len(table) == 390 and table[:6] == uint(first, 32768, 0, size=2)
        for tx, context in ((0, 0), (5, 1), (4, 12), (17, 8)):
            w, h = TRANSFORM_DIMENSIONS[tx]
            square = (w.bit_length() + h.bit_length() - 1) // 2
            offset = 78 * square + 6 * context
            cdf = [int.from_bytes(table[i:i + 2], "big") for i in range(offset, offset + 6, 2)]
            zero, state, updated = reference_symbol(entropy_bits(tile), initial, cdf, True)
            result = request(command, "coefficient_skip", b"", decoder, base, tx, context, True)
            flag, next_decoder, next_model = result["values"]
            assert flag is bool(zero) and state_values(next_decoder, tile) == state
            assert binary(next_model) == table[:offset] + uint(*updated, size=2) + table[offset + 6:]
    assert request(command, "coefficient_defaults", b"", 256) == ""


def first_transform_tests(command):
    raw = (fixtures / "testsrc.avif").read_bytes()[289:]
    picture = request(command, "picture", raw)["values"][0]
    _, _, decoder, cursor = ok(request(command, "tile_start", raw, picture, 0, len(raw)), "Superblock")
    _, _, width, height, decoder, _ = request(command, "block_next", b"", cursor, decoder)["values"]
    mode = request(command, "intra_first", raw, picture, decoder, width, height)
    assert mode["tag"] == "Mode" and mode["values"][0] is False
    tile = raw[20:]
    initial = state_values(mode["values"][3], tile)
    block = BLOCK_DIMENSIONS.index((width, height))
    expected = reference_transform(tile, initial, block, 0, 0, 2, False, True)
    result = request(command, "transform_first", b"", picture, mode, width, height)
    decoder = assert_transform(result, expected, tile)
    tx, w, h = result["values"][0]["values"]
    assert (tx, w, h) == (0, 1, 1)
    model = request(command, "coefficient_defaults", b"", 152)
    packed = binary(model)
    context = int((w, h) != (width, height))
    square = (w.bit_length() + h.bit_length() - 1) // 2
    offset = 78 * square + 6 * context
    cdf = [int.from_bytes(packed[i:i + 2], "big") for i in range(offset, offset + 6, 2)]
    flag, state, updated = reference_symbol(entropy_bits(tile), expected[1], cdf, True)
    assert flag == 0
    actual = request(command, "coefficient_skip", b"", decoder, model, tx, context, True)
    assert actual["values"][0] is bool(flag)
    assert state_values(actual["values"][1], tile) == state
    assert binary(actual["values"][2]) == packed[:offset] + uint(*updated, size=2) + packed[offset + 6:]


def model_symbol(source, state, model, offset, width, update):
    cdf = [int.from_bytes(model[i:i + 2], "big") for i in range(offset, offset + width, 2)]
    code, state, updated = reference_symbol(source, state, cdf, update)
    return code, state, model[:offset] + uint(*updated, size=2) + model[offset + width:]


def reference_residual_type(source, state, model, tx, prediction, filtered, q, reduced, update):
    w, h = TRANSFORM_DIMENSIONS[tx]
    if max(w, h) >= 8 or q == 0:
        return 0, state, model
    context = min(w, h).bit_length() - 1
    direction = prediction if filtered < 0 else (0, 1, 2, 6, 0)[filtered]
    short = reduced or context == 2
    row = context * 13 + direction
    size = 12 if short else 16
    first = 416 + 12 * row if short else 16 * row
    code, state, model = model_symbol(source, state, model, first, size, update)
    kind = (9, 0, 3, 1, 2)[code] if short else (9, 0, 10, 11, 3, 1, 2)[code]
    return kind, state, model


def reference_residual_end(source, state, model, tx, kind, chroma, update):
    w, h = TRANSFORM_DIMENSIONS[tx]
    group = min(w, 8).bit_length() + min(h, 8).bit_length() - 2
    square = (w.bit_length() + h.bit_length() - 1) // 2
    first = (0, 48, 104, 168, 240, 320, 364)[group]
    width = 12 + 2 * group
    row = int(chroma) * 2 + (kind >= 10) if group < 5 else int(chroma)
    value, state, model = model_symbol(source, state, model, first + row * width, width, update)
    pt = value + 1
    if pt <= 2:
        return pt, state, model
    offset = 412 + 6 * (18 * square + 9 * int(chroma) + pt - 3)
    top, state, model = model_symbol(source, state, model, offset, 6, update)
    extra = top
    for _ in range(pt - 3):
        bit, state, _ = reference_symbol(source, state, [16384, 32768, 0], False)
        extra = 2 * extra + bit
    return (1 << (pt - 2)) + 1 + extra, state, model


def assert_residual_symbol(result, expected, tile):
    assert result["tag"] == "Value", result
    value, decoder, tables = result["values"]
    assert value == expected[0] and state_values(decoder, tile) == expected[1]
    assert binary(tables) == expected[2]


def residual_tests(command):
    initial_type = request(command, "residual_type_defaults", b"")
    type_model = binary(initial_type)
    assert len(type_model) == 884
    initial_end = [request(command, "residual_end_defaults", b"", q) for q in (20, 60, 120, 255)]
    assert all(len(binary(v)) == 952 for v in initial_end)
    count_extra = 0
    for tx in range(19):
        for case in range(4):
            tile = hashlib.shake_128(b"av1 residual" + bytes((tx, case))).digest(64)
            source = entropy_bits(tile)
            initial = (32768, 32767 ^ int(source[:15], 2), 15)
            decoder = variant("State", {"bytes": tile.hex()}, *initial)
            direction, filtered = (tx + case) % 13, (-1, 3, 2, -1)[case]
            q, reduced, update = (20, 60, 120, 0)[case], bool(case % 2), case != 0
            expected = reference_residual_type(source, initial, type_model, tx, direction, filtered, q, reduced, update)
            result = request(command, "residual_type", b"", decoder, initial_type, tx, direction, filtered, q, reduced, update)
            assert_residual_symbol(result, expected, tile)
            kind, chroma = (10 if case == 1 else 0), case >= 2
            end_model = binary(initial_end[case])
            expected = reference_residual_end(source, initial, end_model, tx, kind, chroma, update)
            result = request(command, "residual_end", b"", decoder, initial_end[case], tx, kind, chroma, update)
            assert_residual_symbol(result, expected, tile)
            count_extra += expected[0] > 2
    assert count_extra > 8


def first_residual_tests(command):
    raw = (fixtures / "testsrc.avif").read_bytes()[289:]
    picture = request(command, "picture", raw)["values"][0]
    _, _, decoder, cursor = ok(request(command, "tile_start", raw, picture, 0, len(raw)), "Superblock")
    _, _, w, h, decoder, _ = request(command, "block_next", b"", cursor, decoder)["values"]
    mode = request(command, "intra_first", raw, picture, decoder, w, h)
    transform = request(command, "transform_first", b"", picture, mode, w, h)
    dims, decoder, _ = transform["values"]
    tx, tw, th = dims["values"]
    tile = raw[20:]
    source = entropy_bits(tile)
    initial = state_values(decoder, tile)
    skip_model = binary(request(command, "coefficient_defaults", b"", 152))
    flag, state, skip_model = model_symbol(source, initial, skip_model, 6 * ((w, h) != (tw, th)), 6, True)
    assert flag == 0 and tx == 0
    _, _, prediction, _, _ = mode["values"]
    y, _, _, _, _, _, filtered = prediction["values"]
    type_model = binary(request(command, "residual_type_defaults", b""))
    end_model = binary(request(command, "residual_end_defaults", b"", 152))
    kind, state, type_model = reference_residual_type(source, state, type_model, tx, y, filtered, 152, False, True)
    end, state, end_model = reference_residual_end(source, state, end_model, tx, kind, False, True)
    actual = request(command, "residual_first", b"", picture, mode, transform, w, h)
    assert actual["tag"] == "Coefficients"
    got_type, got_end, next_decoder, skip_cdf, type_cdf, end_cdf = actual["values"]
    assert (kind, end) == (0, 5)
    assert (got_type, got_end) == (kind, end)
    assert state_values(next_decoder, tile) == state
    assert tuple(map(binary, (skip_cdf, type_cdf, end_cdf))) == (skip_model, type_model, end_model)
    skipped = variant("Mode", True, *mode["values"][1:])
    empty = request(command, "residual_first", b"", picture, skipped, transform, w, h)
    assert empty["tag"] == "Coefficients" and empty["values"][:3] == [0, 0, decoder]
    initial_levels = request(command, "levels_defaults", b"", 152)
    residual = request(command, "levels_first", b"", picture, transform, actual)
    expected = reference_levels(tile, state, binary(initial_levels), kind, end, 0, 0, True)
    assert expected[:3] == ([-10, 1, 1, 0, -1], 1, (38920, 18942, 65))
    assert_levels(residual, tile, expected)
    empty_levels = request(command, "levels_first", b"", picture, transform, empty)
    assert_levels(empty_levels, tile, ([], 0, state_values(decoder, tile), binary(initial_levels)))
    raster = request(command, "dequant_first", b"", picture, transform, actual, residual, 8)
    assert_raster(raster, 4, 4, [-1990, 265, 0, 0, 265, -265] + [0] * 10)
    inverse = request(command, "inverse_first", b"", picture, transform, actual, raster, 8)
    assert inverse == variant("Residual", 4, 4, {"bytes": signed32(
        [-55, -53, -50, -48, -53, -56, -60, -63, -50, -60, -73, -83, -48, -63, -83, -98]).hex()})
    zero_raster = request(command, "dequant_first", b"", picture, transform, empty, empty_levels, 8)
    assert_raster(zero_raster, 4, 4, [0] * 16)


SCAN_4X4 = (0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15)


def reference_levels(tile, state, model, kind, end, plane, dc, update):
    source = entropy_bits(tile)
    scan = SCAN_4X4 if kind == 0 else (range(16) if kind == 10 else [4 * x + y for y in range(4) for x in range(4)])
    levels = [0] * 16
    offsets = ((0, 1, 6, 6), (1, 6, 6, 21), (6, 6, 21, 21), (6, 21, 21, 21))

    def symbol(offset, width):
        nonlocal state, model
        value, state, model = model_symbol(source, state, model, offset, width, update)
        return value

    def bit():
        nonlocal state
        value, state, _ = reference_symbol(source, state, [16384, 32768, 0], False)
        return value

    for i in reversed(range(end)):
        pos = scan[i]
        y, x = divmod(pos, 4)

        def total(points, limit):
            return sum(min(limit, levels[4 * (y + dy) + x + dx])
                       for dy, dx in points if y + dy < 4 and x + dx < 4)

        if i == end - 1:
            ctx = 0 if i == 0 else 1 if i <= 2 else 2 if i <= 4 else 3
            level = 1 + symbol(8 * (4 * plane + ctx), 8)
        else:
            if kind == 0:
                bias = offsets[y][x]
                points = ((0, 1), (1, 0), (1, 1), (0, 2), (2, 0))
            else:
                vertical = kind == 10
                bias = 26 + 5 * min(y if vertical else x, 2)
                points = ((0, 1), (1, 0), *((d, 0) if vertical else (0, d) for d in (2, 3, 4)))
            ctx = 0 if kind == 0 and pos == 0 else bias + min((total(points, 3) + 1) // 2, 4)
            level = symbol(320 + 10 * (42 * plane + ctx), 10)
        if level > 2:
            near = max(y, x) <= 1 if kind == 0 else (y == 0 if kind == 10 else x == 0)
            bias = 0 if pos == 0 else 7 if near else 14
            extra = (1, 1) if kind == 0 else (2, 0) if kind == 10 else (0, 2)
            ctx = bias + min((total(((0, 1), (1, 0), extra), 15) + 1) // 2, 6)
            for _ in range(4):
                more = symbol(4520 + 10 * (21 * plane + ctx), 10)
                level += more
                if more != 3:
                    break
        levels[pos] = level
    values, category = [], 0
    for i in range(end):
        level = levels[scan[i]]
        negative = level and (symbol(6200 + 6 * (3 * plane + dc), 6) if i == 0 else bit())
        if level == 15:
            width = 0
            while not bit():
                width += 1
                assert width <= 31
            suffix = 1
            for _ in range(width):
                suffix = 2 * suffix + bit()
            level = 14 + suffix
        if i == 0 and level:
            category = 1 if negative else 2
        level &= 0xfffff
        values.append(-level if negative else level)
    return values, category, state, model


def assert_levels(actual, tile, expected):
    values, dc, state, model = expected
    assert isinstance(actual, dict) and actual["tag"] == "Quantized", actual
    packed, cul, category, decoder, next_model = actual["values"]
    assert binary(packed) == signed32(values)
    assert (cul, category) == (min(63, sum(map(abs, values))), dc)
    assert state_values(decoder, tile) == state
    assert binary(next_model) == model


def levels_tests(command):
    for tx, dimensions in enumerate(TRANSFORM_DIMENSIONS):
        w, h = (min(32, 4 * d) for d in dimensions)
        for kind in (0, 9, 10, 11):
            result = request(command, "levels_scan", b"", tx, kind)
            if kind >= 10 and max(w, h) > 16:
                assert result == "Invalid"
                continue
            scan = [(x, y) for y in range(h) for x in range(w)]
            if kind < 10:
                scan.sort(key=lambda pt: (sum(pt), -pt[1] if w > h or (w == h and sum(pt) % 2 == 0) else pt[1]))
            elif kind == 11:
                scan.sort()
            cls = 0 if kind < 10 else 2 if kind == 10 else 1
            assert result["tag"] == "Raster"
            assert result["values"][:3] == [w, h, cls]
            assert binary(result["values"][3]) == uint(*(w * y + x for x, y in scan), size=2)
    assert request(command, "levels_scan", b"", 19, 0) == "Invalid"

    # Give the largest base and extension symbols most of the probability
    # mass so the Golomb tails are exercised even in these small blocks.
    wide = (uint(64, 128, 32768, 0, size=2) * 40
            + uint(64, 128, 192, 32768, 0, size=2) * 588
            + uint(16384, 32768, 0, size=2) * 6)
    covered = set()
    for case in range(12):
        tile = hashlib.shake_128(b"AV1 signed coefficients" + bytes((case,))).digest(64)
        decoder = request(command, "entropy_open", tile)
        initial = state_values(decoder, tile)
        kind, plane, dc = (0, 10, 11)[case % 3], (case // 3) % 2, case % 3
        end = (1, 5, 9, 16)[case % 4]
        update = case < 8
        model = binary(request(command, "levels_defaults", b"", (0, 35, 100, 150)[case % 4])) if update else wide
        expected = reference_levels(tile, initial, model, kind, end, plane, dc, update)
        covered.update(expected[0])
        actual = request(command, "levels_read", b"", decoder, {"bytes": model.hex()}, 0, kind, end, bool(plane), dc, update)
        assert_levels(actual, tile, expected)
    assert min(covered) < -15 and max(covered) > 15 and 0 in covered
    assert request(command, "levels_read", b"", decoder, {"bytes": wide.hex()}, 0, 0, 17, False, 0, True) == "Invalid"

    # A 64x64 transform uses the full 1024-position adjusted scan.
    tile = hashlib.shake_128(b"AV1 large transform").digest(4096)
    model = (uint(32700, 32720, 32768, 0, size=2) * 40
             + uint(32700, 32720, 32740, 32768, 0, size=2) * 588
             + uint(16384, 32768, 0, size=2) * 6)
    decoder = request(command, "entropy_open", tile)
    result = request(command, "levels_read", b"", decoder, {"bytes": model.hex()}, 4, 0, 1024, False, 0, False)
    assert result["tag"] == "Quantized"
    packed, _, _, _, next_model = result["values"]
    assert len(binary(packed)) == 4096 and binary(packed)[-4:] != bytes(4)
    assert binary(next_model) == model


def signed32(values):
    return b"".join(value.to_bytes(4, "little", signed=True) for value in values)


def assert_raster(result, width, height, expected):
    assert isinstance(result, dict) and result["tag"] == "Raster", result
    w, h, data = result["values"]
    assert (w, h) == (width, height)
    assert binary(data) == signed32(expected)


def dequantization_tests(command):
    for depth, last in ((8, (1336, 1828)), (10, (5347, 7312)), (12, (21387, 29247))):
        assert request(command, "dequant_steps", b"", depth, 0, -8, -5) == variant("Quantizer", 4, 4)
        assert request(command, "dequant_steps", b"", depth, 255, 6, 12) == variant("Quantizer", *last)
    assert request(command, "dequant_steps", b"", 8, 152, 0, 0) == variant("Quantizer", 199, 265)
    assert request(command, "dequant_steps", b"", 9, 0, 0, 0) == "Invalid"

    def weights(level, chroma, tx):
        result = request(command, "quant_weights", b"", level, chroma, tx)
        assert result["tag"] == "Weights"
        return binary(result["values"][0])

    # Reference hashes are over the matrix entries in AV1 section 9.5.3.
    square = b"".join(weights(level, chroma, 0) for level in range(15) for chroma in (False, True))
    assert hashlib.sha256(square).hexdigest() == "71af1e7fded5d75a7e8edb05b658938610b802d1adea1ce94ba272e6cb08df88"
    ids = (0, 1, 2, 3, 5, 6, 7, 8, 9, 10, 13, 14, 15, 16)
    shapes = b"".join(weights(7, chroma, tx) for tx in ids for chroma in (False, True))
    assert hashlib.sha256(shapes).hexdigest() == "5d6f8b1275a5f5235ed03f6edf44c0aec2b332581c1d0328fc604db52e6618fc"
    for tx, original in ((4, 3), (11, 3), (12, 3), (17, 9), (18, 10)):
        assert weights(7, False, tx) == weights(7, False, original)
    assert weights(15, False, 0) == b""
    assert request(command, "quant_weights", b"", 16, True, 0) == "Invalid"

    settings = variant("Values", 152, variant("Delta", 0, 0, 0, 0, 0), variant("Levels", 15, 2, 15))
    data = signed32((-10, 8, -3))
    weighted = request(command, "dequant_plane", data, settings, 0, 0, 8, 152, 1, False)
    assert_raster(weighted, 4, 4, [-250, 264, 0, 0, -1317] + [0] * 11)
    flat = [-1990, 2120, 0, 0, -795] + [0] * 11
    for kind, plane, lossless in ((0, 0, False), (0, 2, False), (0, 1, True), (9, 1, False)):
        result = request(command, "dequant_plane", data, settings, 0, kind, 8, 152, plane, lossless)
        assert_raster(result, 4, 4, flat)

    for tx, divisor in ((0, 1), (3, 2), (4, 4), (9, 2), (18, 2)):
        w, h = (min(32, d * 4) for d in TRANSFORM_DIMENSIONS[tx])
        amplitudes = (-7, 1048575, -1048575)
        scan = (0, w, 1) if w > h else (0, 1, w)
        expected = [0] * (w * h)
        for pos, level, step in zip(scan, amplitudes, (21387, 29247, 29247)):
            magnitude = (abs(level) * step) % (1 << 24) // divisor
            expected[pos] = min((1 << 19) - 1, magnitude) if level > 0 else -min(1 << 19, magnitude)
        result = request(command, "dequant", signed32(amplitudes), tx, 0, 12, 255, 0, 0, "")
        assert_raster(result, w, h, expected)
    assert request(command, "dequant", b"\x00", 0, 0, 8, 152, 0, 0, "") == "Invalid"
    assert request(command, "dequant", data, 0, 0, 8, 152, 0, 0, {"bytes": "20"}) == "Invalid"


def inverse_tests(command):
    divisors = (1, 2, 4, 4, 4, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 4, 4, 4, 4)

    def inverse(data, tx, kind):
        result = request(command, "inverse", signed32(data), tx, kind, 8, False)
        assert result["tag"] == "Residual"
        w, h, packed = result["values"]
        raw = binary(packed)
        return w, h, [int.from_bytes(raw[i:i + 4], "little", signed=True) for i in range(0, len(raw), 4)]

    for tx, (width, height) in enumerate(TRANSFORM_DIMENSIONS):
        w, h = 4 * width, 4 * height
        data = [3200] + [0] * (min(32, w) * min(32, h) - 1)
        # A single DC coefficient gives a constant block. Rectangular 2:1
        # transforms also scale by 1/sqrt(2) before the row pass.
        if max(w, h) == 2 * min(w, h):
            data_normalized = (3200 * 2896 + 2048) // 4096
        else:
            data_normalized = 3200
        divisor = divisors[tx]
        row = ((data_normalized * 2896 + 2048) // 4096 + divisor // 2) // divisor
        expected = ((row * 2896 + 2048) // 4096 + 8) // 16
        assert inverse(data, tx, 0) == (w, h, [expected] * (w * h))

    data = [i * i % 71 - 35 for i in range(8 * 16)]
    w, h, base = inverse(data, 7, 3)
    assert (w, h) == (8, 16)
    rows = [base[i * w:(i + 1) * w] for i in range(h)]
    assert inverse(data, 7, 8)[2] == [sample for row in reversed(rows) for sample in row]
    assert inverse(data, 7, 7)[2] == [sample for row in rows for sample in reversed(row)]
    assert inverse(data, 7, 6)[2] == list(reversed(base))
    assert request(command, "inverse", bytes(64), 1, 0, 8, False) == "Invalid"
    assert request(command, "inverse", signed32([32768] + [0] * 15), 0, 0, 8, False) == "Invalid"
    assert request(command, "inverse", bytes(64), 0, 9, 8, True) == "Invalid"

    for depth in (8, 10, 12):
        limit = (1 << depth) - 1
        pred = uint(0, size=2) + limit.to_bytes(2, "little") + b"\x20\x00\x40\x00"
        residual = variant("Residual", 2, 2, {"bytes": signed32((-100, 100, -5, 6)).hex()})
        result = request(command, "compose", pred, residual, depth)
        assert result["tag"] == "Samples" and result["values"][:2] == [2, 2]
        assert binary(result["values"][2]) == pred[:4] + b"\x1b\x00\x46\x00"
    assert request(command, "compose", b"\x00\x01" * 4, residual, 8) == "Invalid"


def lossless_reconstruction_tests(command):
    fixture = (fixtures / "mono-lossless.avif").read_bytes()
    _, width, height, _, payload = ok(request(command, "image", fixture, len(fixture)), "Coded")
    assert (width, height) == (16, 16)
    raw = binary(payload)
    picture = request(command, "picture", raw)["values"][0]
    _, _, decoder, cursor = ok(request(command, "tile_start", raw, picture, 0, len(raw)), "Superblock")
    _, _, w, h, decoder, _ = request(command, "block_next", b"", cursor, decoder)["values"]
    mode = request(command, "intra_first", raw, picture, decoder, w, h)
    assert mode["values"][2]["values"][0] == 12
    transform = request(command, "transform_first", b"", picture, mode, w, h)
    header = request(command, "residual_first", b"", picture, mode, transform, w, h)
    assert header["values"][:2] == [0, 10]
    levels = request(command, "levels_first", b"", picture, transform, header)
    dequant = request(command, "dequant_first", b"", picture, transform, header, levels, 8)
    residual = request(command, "inverse_first", b"", picture, transform, header, dequant, 8)
    result = request(command, "reconstruct_first", raw, mode, residual)
    assert result["tag"] == "Samples" and result["values"][:2] == [4, 4]
    # Original PCM before encoding with libaom-av1 in lossless mode.
    source = bytes((37 + 11 * x + 17 * y) % 256 for y in range(16) for x in range(16))
    expected = b"".join(bytes((source[y * 16 + x], 0)) for y in range(4) for x in range(4))
    assert binary(result["values"][2]) == expected


def sample_bytes(samples):
    return b"".join(sample.to_bytes(2, "little") for sample in samples)


def lossless_image_tests(command):
    fixtures_and_samples = (
        ("mono-lossless.avif", 16, 16, 8, lambda x, y: (37 + 11 * x + 17 * y) % 256),
        ("mono-edge-lossless.avif", 19, 13, 8, lambda x, y: (37 + 11 * x + 17 * y + 3 * x * y % 17) % 256),
        ("mono-multisb-lossless.avif", 131, 135, 8, lambda x, y: (37 + 11 * x + 17 * y + 3 * x * y % 17) % 256),
        ("mono-multitile-lossless.avif", 261, 263, 8, lambda x, y: (53 + 7 * x + 23 * y + 5 * x * y % 19) % 256),
        # libaom 128x128 superblock with partitioning disabled.
        ("mono-large-block-lossless.avif", 128, 128, 8, lambda x, y: 16 + x // 2 + y // 2 + 2 * (x // 16) + 3 * (y // 16)),
        ("mono12-lossless.avif", 16, 16, 12, lambda x, y: (127 + 73 * x + 107 * y + 13 * x * y) % 4096),
    )
    for name, w, h, depth, sample in fixtures_and_samples:
        data = (fixtures / name).read_bytes()
        result = request(command, "lossless_image", data, w * h)
        assert isinstance(result, dict) and result["tag"] == "Pixels", (name, result)
        assert result["values"][:3] == [w, h, depth]
        assert binary(result["values"][3]) == sample_bytes(sample(x, y) for y in range(h) for x in range(w))
        assert request(command, "lossless_image", data, w * h - 1) == "OutputLimit"
        assert request(command, "lossless_image", data[:-1], w * h) == "Invalid"
    color = (fixtures / "testsrc.avif").read_bytes()
    assert request(command, "lossless_image", color, 768) == "Unsupported"


def lossless_color_tests(command):
    # Lossless libaom still images generated from independent raw YUV planes.
    cases = (
        ("color420-multitile-lossless.avif", 129, 131, 8, True, True),
        ("color422-lossless.avif", 19, 15, 8, True, False),
        ("color420-10-lossless.avif", 19, 19, 10, True, True),
        ("color444-12-lossless.avif", 17, 15, 12, False, False),
    )
    patterns = (
        lambda x, y: 53 + 7 * x + 23 * y + 5 * x * y % 19,
        lambda x, y: 41 + 17 * x + 11 * y + 3 * x * y % 23,
        lambda x, y: 71 + 11 * x + 19 * y + 7 * x * y % 29,
    )
    for name, w, h, depth, subx, suby in cases:
        data = (fixtures / name).read_bytes()
        result = request(command, "lossless_color", data, w * h)
        assert isinstance(result, dict) and result["tag"] == "Pixels", (name, result)
        assert result["values"][:6] == [w, h, depth, False, subx, suby]
        planes = result["values"][6]
        assert planes["tag"] == "Samples"
        cw, ch = (w + subx) // (1 + subx), (h + suby) // (1 + suby)
        for plane, (pw, ph), sample in zip(planes["values"], ((w, h), (cw, ch), (cw, ch)), patterns, strict=True):
            expected = sample_bytes((sample(x, y) * (depth - 7) + 5 * x * y) % (1 << depth)
                                    for y in range(ph) for x in range(pw))
            assert binary(plane) == expected, name
        assert request(command, "lossless_color", data, w * h - 1) == "OutputLimit"
        assert request(command, "lossless_color", data[:-1], w * h) == "Invalid"
        assert request(command, "lossless_image", data, 0) == "Unsupported"

    mono = (fixtures / "mono-lossless.avif").read_bytes()
    result = request(command, "lossless_color", mono, 256)
    assert result["tag"] == "Pixels"
    assert result["values"][:6] == [16, 16, 8, True, True, True]
    assert list(map(binary, result["values"][6]["values"])) == [
        sample_bytes((37 + 11 * x + 17 * y) % 256 for y in range(16) for x in range(16)), b"", b"",
    ]
    lossy = (fixtures / "testsrc.avif").read_bytes()
    assert request(command, "lossless_color", lossy, 768) == "Unsupported"


def assert_lossy_image(command, name, w, h, depth, mono, subx, suby, expected):
    data = (fixtures / name).read_bytes()
    result = request(command, "decode_image", data, w * h)
    assert isinstance(result, dict) and result["tag"] == "Pixels", (name, result)
    assert result["values"][:6] == [w, h, depth, mono, subx, suby]
    planes = result["values"][6]
    assert planes["tag"] == "Samples"
    y, u, v = map(binary, planes["values"])
    cw, ch = (w + subx) // (1 + subx), (h + suby) // (1 + suby)
    chroma = 0 if mono else 2 * cw * ch
    assert (len(y), len(u), len(v)) == (2 * w * h, chroma, chroma)
    assert hashlib.sha256(y + u + v).hexdigest() == expected, name
    assert request(command, "decode_image", data, w * h - 1) == "OutputLimit"
    assert request(command, "decode_image", data[:-1], w * h) == "Invalid"
    assert request(command, "lossless_color", data, w * h) == "Unsupported"
    assert request(command, "lossless_image", data, w * h) == "Unsupported"


def lossy_image_tests(command):
    # libaom still images with in-loop filters disabled. The hashes cover all
    # Y, U and V samples decoded by dav1d, packed as unsigned 16-bit little-endian.
    cases = (
        ("mono-lossy-multitile.avif", 129, 131, 8, True, True, True, "16e65d8b9c80dfd565289f473a98bf3065cbeb0c92e5908f54490f24f7a74f39"),
        ("mono-lossy-4x4.avif", 17, 19, 8, True, True, True, "4ac1eca70c41d8d6d6a32af2409b24fd52ec52a28280b87bb7751e16492a5ea1"),
        ("mono10-lossy.avif", 23, 17, 10, True, True, True, "7740c50ba0d0f25f1fd49fbadd72555913486f32560d03a62e269de8eca01416"),
        ("mono12-lossy.avif", 18, 21, 12, True, True, True, "8c8de50aa623548963b4dbdcf43d51ab59d063e888cfafc8fe7d26f6dd6e3929"),
        ("color420-lossy-multitile.avif", 129, 131, 8, False, True, True, "7caa924d610f7db94b5c251fb6dfac89f46b71040888f8a672ba2592036dd52c"),
        ("color420-lossy-odd.avif", 19, 15, 8, False, True, True, "a32b7e4771edd3380232864863454192bdd7b839487a84635aad37023e27ba4f"),
        ("color420-lossy-4x4.avif", 11, 9, 8, False, True, True, "5c165060a3720abb65d7d485d6efc4e1eb77105d2b99c25564ff0da0b058bc63"),
        ("color422-lossy.avif", 19, 15, 8, False, True, False, "6abe6f33780ef96654b9993add049fcf53456c8f3f277ea9e8f2d9baed8bc14a"),
        ("color444-lossy.avif", 16, 16, 8, False, False, False, "9a634d7b5493c59a419643cb57464a350197242dae207ffbbe080fed805b6e01"),
        ("color420-10-lossy.avif", 19, 19, 10, False, True, True, "87fd7e1bab280cdd87292aefdde20bbe312a4ef5b8329e4550d01eefdb5c3e4a"),
        ("color444-12-lossy.avif", 17, 15, 12, False, False, False, "1cc78afffa62beda674b2b82ed48de8f1fac754b19d1cc0a88c8a5c32532ba6b"),
    )
    for entry in cases:
        assert_lossy_image(command, *entry)

    lossless = (fixtures / "color422-lossless.avif").read_bytes()
    assert request(command, "decode_image", lossless, 285) == request(command, "lossless_color", lossless, 285)


def delta_q_key_tests(command):
    # libaom deltaq-mode=4, with four 64x64 superblocks in each tile.
    # The two-tile image also uses deblocking and CDEF. Hashes cover the
    # complete dav1d YUV output packed as unsigned 16-bit little-endian.
    assert_lossy_image(command, "color420-delta-q.avif", 128, 96, 8, False, True, True,
                      "d8634efadb4872920e1bab6c51e7c10a2a632a01f5528e8235171f317e093fdb")
    assert_lossy_image(command, "color420-delta-q-multitile.avif", 256, 128, 8, False, True, True,
                      "41936c35b5930636ce606cf219bd2c86a7dafc182ddf4e493bd4852a9ba0b4d0")


def delta_lf_key_tests(command):
    # libaom delta-lf-mode=1 with two tiles and CDEF, measured from dav1d YUV.
    assert_lossy_image(command, "color420-delta-lf.avif", 256, 128, 8, False, True, True,
                      "0182dc57dc3cfb6ab2e2e4332f1a95ab16aaa43c31168027d873f12ae9a1d9a2")


def segmented_image_tests(command):
    # Keyframes encoded with libaom AQ mode 1. The loop-filter cases retain the
    # tile data and add signed per-plane filter offsets to the segment features.
    # Hashes cover complete dav1d YUV output in unsigned 16-bit little-endian.
    cases = (
        ("color420-segment-q.avif", 128, 96, 8, False, True, True,
         "267408902443d5527070309bb593a86ec3c47c7e2f67824c9b1c629dca545ec0"),
        ("color420-segment-lf.avif", 128, 96, 8, False, True, True,
         "cddcfbdc8a8cb4d30f3e21b09c25b94c18fe478f06762335c757c2e9e9648df1"),
        ("color420-10-segment-q-multitile.avif", 192, 96, 10, False, True, True,
         "44ee3f693a51dd098f790d871f7590edbc8983ade4b9e0f9e6ff6f4ff572c975"),
        ("color420-10-segment-lf-multitile.avif", 192, 96, 10, False, True, True,
         "23adfc53d017756a26a65d4a4750aa35d711e9acadb6e2f7bb7f983f130d1b3e"),
        ("color420-12-segment-q-multitile.avif", 192, 96, 12, False, True, True,
         "fa590f5c6887b2855dc6d45625f31446fa9a2abc115a474be5993ade9bb00af1"),
    )
    for entry in cases:
        assert_lossy_image(command, *entry)


def lossless_segment_tests(command):
    # libaom ROI fixtures with a mix of zero/nonzero block quantizers, and
    # with all segments lossless. The hashes cover dav1d's complete planes.
    assert_lossy_image(command, "color420-mixed-lossless-segments.avif", 16, 240, 8, False, True, True,
                       "eb538d2cde1905e37ed95043b8fe3a0346805236b6176659d12af344ca94b1eb")
    data = (fixtures / "color420-lossless-segments.avif").read_bytes()
    limit = 16 * 240
    result = request(command, "lossless_color", data, limit)
    assert result["tag"] == "Pixels" and result["values"][:6] == [16, 240, 8, False, True, True]
    y, u, v = map(binary, result["values"][6]["values"])
    assert hashlib.sha256(y + u + v).hexdigest() == "516f30b6acc0b03ee4ab30ec45e0b56c5aec3e44e03bfa51ff22fdc281a68410"
    assert request(command, "decode_image", data, limit) == result
    assert request(command, "lossless_color", data, limit - 1) == "OutputLimit"
    assert request(command, "lossless_color", data[:-1], limit) == "Invalid"


def superres_image_tests(command):
    # SVT-AV1 fixtures cover padded coded edges and restoration on the upscaled grid.
    cases = (
        ("color420-superres.avif", 128, 96, 8, 93, 11, "None",
         "900492cadc7a215a5b80ca8e735beebcffbff01a69b4c6a2103a550b178da944"),
        ("color420-10-superres.avif", 128, 96, 10, 79, 13, "None",
         "5ad0cfca274a745a8235b8b158b8f0d4e7e5a523c63430b2d8dda79730346d27"),
        ("color420-superres-restored.avif", 528, 256, 8, 384, 11, variant("Units", 2, 0, 0, 256, 256),
         "0135fbed453aa6e4521c9ece14918b95667e49693dd87c7c5e0068fafc597cae"),
    )
    for name, width, height, depth, coded_width, denominator, restoration, expected in cases:
        assert_lossy_image(command, name, width, height, depth, False, True, True, expected)
        data = (fixtures / name).read_bytes()
        _, _, _, _, payload = ok(request(command, "image", data, len(data)), "Coded")
        complete, _, _ = ok(request(command, "picture", binary(payload)), "Key")
        size = complete["values"][0]["values"][0]["values"][0]
        assert size == variant("Raster", coded_width, height, width, width, height, denominator)
        assert complete["values"][3] == restoration


def restored_image_tests(command):
    # dav1d reference samples cover Wiener, self-guided and switchable
    # restoration, multiple units per plane, and units crossing tile edges.
    cases = (
        ("mono-lossy-filtered.avif", 135, 141, 8, True, True, True, "04acbc31bbeca615c0b3ddfe75b8ac40effb290999ddc7c542ee5fd8e83b13e3"),
        ("mono-sgr.avif", 129, 107, 8, True, True, True, "5a04549195f48a4bf0afffdeaba9d28fa7ad62d490c07abac629ec852ed3c279"),
        ("color420-restored-multitile.avif", 389, 131, 8, False, True, True, "c085134a6cc14b016a298fe45df28bae852109046bfe77ef02bf484aa4dce7f4"),
        ("color422-10-restored.avif", 135, 141, 10, False, True, False, "30c0ff03f0996d2bd3108ba110cbd85517820da8d4bda0125a2ab23566f21a45"),
        ("color444-12-restored-multitile.avif", 161, 393, 12, False, False, False, "8451dd15ead48babe32cab75b74c937297a86f21b363b5aa886d3a319ad4555c"),
    )
    for entry in cases:
        assert_lossy_image(command, *entry)

    profiles = (
        ("color420-restored-multitile.avif", [3, 3, 3, 128, 128]),
        ("color444-12-restored-multitile.avif", [2, 3, 1, 256, 256]),
    )
    for name, restoration in profiles:
        coded = (fixtures / name).read_bytes()
        _, _, _, _, payload = ok(request(command, "image", coded, len(coded)), "Coded")
        complete, count, _ = request(command, "picture", binary(payload))["values"][0]["values"]
        assert count == 4
        assert complete["values"][3] == {"tag": "Units", "values": restoration}


def filtered_image_tests(command):
    # Deblock-only, CDEF-only and combined frames. All visible Y/U/V samples
    # are compared with dav1d, including odd edges and boundaries between tiles.
    cases = (
        ("mono-deblock.avif", 135, 141, 8, True, True, True, "b5234514b1da67c2534c5eafe6e24fb69573c9ee76214f76e8cc4fd43bdeaf4c"),
        ("mono-deblock-multitile.avif", 129, 131, 8, True, True, True, "d3e76a645b308144547b1ebe2e560ecc7ee4aec797af8a9fe08747336ac30a6c"),
        ("mono-cdef.avif", 135, 141, 8, True, True, True, "5230371017bdc96c2aa50999b567d1811b81da5fcb53d49b42e410d2ac13a278"),
        ("mono-deblock-cdef.avif", 135, 141, 8, True, True, True, "2ec17693092488c4cd6131b3a6a8521b27e0c6ec65f78efe9bbef9066327b348"),
        ("color420-filtered-multitile.avif", 129, 131, 8, False, True, True, "d43987880f4c599dc11070bfd7aefdd8a3abed09689c57ac2a1d6adf1edd1dff"),
        ("color422-filtered.avif", 71, 67, 8, False, True, False, "f623687bf6a21620b2c9c9b84fbc2b33767a6a025bb1ce4b4502e1b7b1705b32"),
        ("color420-10-filtered.avif", 131, 137, 10, False, True, True, "795ca2c21e930906a9d2356fe7350904257d24096ea0f57c2a1cf227a4ade918"),
        ("color444-12-filtered.avif", 81, 69, 12, False, False, False, "120467c5704b6dd5dcf6906bba0a46d7577b7fd4923e24cb5331fae04f690ee8"),
        ("color420-filtered-cdef2.avif", 385, 257, 8, False, True, True, "57aa3a1cc72f6fe68988366a22f18f81d1aa3e6a60cfd7e22bc49859523096a7"),
    )
    for entry in cases:
        assert_lossy_image(command, *entry)

    coded = (fixtures / "color420-filtered-cdef2.avif").read_bytes()
    _, width, height, _, payload = ok(request(command, "image", coded, len(coded)), "Coded")
    complete, count, _ = request(command, "picture", binary(payload))["values"][0]["values"]
    assert (width, height, count) == (385, 257, 4)
    assert complete["values"][2]["values"][1] == 2


def intra_prediction_tests(command):
    above = {"bytes": sample_bytes(19 + 11 * i for i in range(13)).hex()}
    left = {"bytes": sample_bytes(187 - 7 * i for i in range(10)).hex()}
    cases = (
        (8, 8, 1, 1, True, False, "964cdaf527c201cecc1b0a96ab8436856dd1d8e6389f6b4fff43b3b68b54d1db"),
        (8, 16, 3, -1, True, True, "7c7a736877cfc3342940f549c3b7003b1814b8542f1e4966e2e8e8a7494974de"),
        (16, 8, 4, -3, True, False, "d383859f9f811992f23849ba918819b1fb18abcfaf865301dc9bfd039d3d294b"),
        (8, 16, 5, 3, True, True, "c7f0d1a687c23d85061282a7609fef89f8fc9478fa9770547792348648ad1895"),
        (8, 8, 6, -1, False, False, "87daf3ae9733396a42f93542e3f2c8192f46cf547d81668fbb29298dcd35c525"),
        (8, 8, 7, 2, True, False, "d451bf88fac8a24a39864cdb3b55d7f17fac523f39592b0ccfaad0b5bf39f91c"),
        (8, 8, 8, 0, True, False, "dea1ebd4943338213b8c1dddbb3a720aa6dc28870f81ed73d217e513caf57d2c"),
        (8, 16, 9, 0, False, False, "54136e79ce662f27ad9df0c94cfafe50b9a37d99ba668dc3246c576849fbd01c"),
        (8, 16, 10, 0, False, False, "64e0582c65ee3173fb2efa4de325d1d51ae44b7c70c1ace9dccccab52001cfd7"),
        (8, 16, 11, 0, False, False, "8a00ed15c85eff2072fadeb6fb2439724a6c220c4ed9f46b8a40d3cd32ff9c21"),
        (4, 8, 12, 0, True, False, "6c5ce872d8ea71444b431387d5aa7a0c3406165bb1b964aaccb895a4d68f77f1"),
    )
    # Known answers from a reference implementation of AV1 section 7.11.2.
    for w, h, mode, delta, filters, smooth, expected in cases:
        prediction = request(command, "intra_pixels", b"", mode, delta, w, h, 8, above, left, 100, filters, smooth)
        assert prediction["tag"] == "Prediction" and prediction["values"][:2] == [w, h]
        assert hashlib.sha256(binary(prediction["values"][2])).hexdigest() == expected, (w, h, mode, delta)
    empty = request(command, "intra_pixels", b"", 0, 0, 4, 4, 10, "", "", 0, True, False)
    assert empty == variant("Prediction", 4, 4, "\0\x02" * 16)
    assert request(command, "intra_pixels", b"", 3, 4, 8, 8, 8, above, left, 100, True, False) == "Invalid"
    assert request(command, "intra_pixels", b"", 3, 0, 8, 8, 8, "\0\x01", left, 100, True, False) == "Invalid"

    filtered = []
    for mode in range(5):
        result = request(command, "filtered_pixels", b"", mode, 8, 8, 8, above, left, 100)
        assert result["tag"] == "Prediction" and result["values"][:2] == [8, 8]
        filtered.append(binary(result["values"][2]))
    assert hashlib.sha256(b"".join(filtered)).hexdigest() == "8e4218ebbaa5b4f6bfead6cfd25e5c9209e8b5aab7049232019dbff3c2256b8d"


def video_header_tests(command):
    # Low-overhead OBUs from libaom IVF encodes with and without reordered frames.
    # Expected fields were recorded with FFmpeg trace_headers.
    counts = [0, 0, 0]
    for kind in ("closed", "reordered", "resilient"):
        data = (fixtures / f"av1-video-{kind}.obu").read_bytes()
        expected = json.loads((fixtures / f"av1-video-{kind}.json").read_text())
        width, height = expected["width"], expected["height"]
        raster = variant("Raster", width, height, width, width, height, 8)
        records = iter(expected["frames"])
        position = 0
        decoder = None
        while position < len(data):
            obu, temporal, spatial, first, end, sized = request(command, "obu", data, position)["values"]
            assert position < first <= end <= len(data) and sized
            position = end
            if obu == 1:
                sequence = data[first:end]
                decoder, = request(command, "video_start", sequence)["values"]
                empty_decoder = decoder
            if obu not in (3, 6):
                continue
            record = next(records)
            payload = data[first:end]
            result = request(command, "video_header", payload, decoder, temporal, spatial)
            header, next_decoder = ok(result, "Read")
            if "existing" in record:
                counts[2] += 1
                assert header == variant("Existing", variant("ShowExisting", *record["existing"]), raster)
                assert next_decoder == decoder
                continue

            counts[0 if record["display"][1] else 1] += 1
            assert header["tag"] == "Coded"
            (control, size, prediction, freeze, layout, quantization,
             ref_map, quant_at, following) = header["values"]
            assert size == raster and freeze is record["freeze"]
            cols, rows, lg_cols, lg_rows, _, _, update, size_bytes, _ = layout["values"]
            assert [lg_cols, lg_rows, update, size_bytes] == record["layout"]
            assert (cols, rows) == (1 << lg_cols, 1 << lg_rows)
            assert [quantization["values"][0], quant_at, following] == record["q"]
            assert control["tag"] == "Coded"
            display, tools, refs, geometry_at = control["values"]
            assert display == variant("State", *record["display"])
            assert tools == variant("Motion", *record["tools"])
            assert geometry_at == record["geometry"]
            if "refs" not in record:
                assert prediction == variant("Intra", *record["prediction"]) and ref_map == ""
                assert refs["tag"] == "Intra"
                refresh, hints = refs["values"]
                if record["display"][0] == 0:
                    key_payload = payload
            else:
                assert prediction == variant("Inter", *record["prediction"])
                assert refs["tag"] == "Explicit"
                primary, refresh, hints, selected, deltas = refs["values"]
                assert primary == record["primary"]
                expected_deltas = b"".join(n.to_bytes(4, "little") for n in record.get("deltas", []))
                assert binary(deltas) == expected_deltas
                assert list(binary(selected)) == list(binary(ref_map)) == record["refs"]
                if kind == "closed" and record["tools"][-1] == 1:
                    video_reference_syntax_tests(command, payload, decoder, empty_decoder, temporal, spatial, record, raster)
                    video_frame_id_tests(command, sequence, key_payload, payload, record)
                    video_hidden_key_tests(command, key_payload, empty_decoder, raster)
                if kind == "resilient" and record["tools"][-1] == 1:
                    video_invalid_hint_test(command, payload, decoder, record)
            assert refresh == record["refresh"] and list(binary(hints)) == record["hints"]
            assert request(command, "video_header", payload[:quant_at // 8],
                           decoder, temporal, spatial) == refused("Malformed")
            decoder = next_decoder
        assert next(records, None) is None
    assert counts == [46, 2, 2]


def video_reference_syntax_tests(command, payload, decoder, empty_decoder, temporal, spatial, record, raster):
    # The first inter frame references only the initial key frame.
    bits = "".join(f"{b:08b}" for b in payload[:(record["q"][-1] + 7) // 8])
    assert record["refs"] == [0] * 7
    assert bits[record["override_at"]] == bits[record["geometry"]] == bits[record["short_at"]] == "0"

    # Inherit the key frame's raster through found_ref[0], in place of
    # render_and_frame_size_different. Both flags occupy the same bit.
    override, geometry = record["override_at"], record["geometry"]
    inherited = bits[:override] + "1" + bits[override + 1:geometry] + "1" + bits[geometry + 1:]
    header, _ = ok(request(command, "video_header", video_header_bits(inherited), decoder, temporal, spatial), "Read")
    assert header["values"][1] == raster
    assert header["values"][-2:] == record["q"][1:]

    # Signal only LAST and GOLDEN. With equal saved order hints, the
    # remaining forward references use the highest unused slots first.
    short = record["short_at"]
    compact = bits[:short] + "1" + "000000" + bits[short + 22:]
    header, _ = ok(request(command, "video_header", video_header_bits(compact), decoder, temporal, spatial), "Read")
    assert list(binary(header["values"][-3])) == [0, 7, 6, 0, 5, 4, 3]
    assert header["values"][-2:] == [pos - 15 for pos in record["q"][1:]]
    assert request(command, "video_header", payload, empty_decoder, temporal, spatial) == refused("MissingReference")


def video_header_bits(value):
    return bitstream([(int(value, 2), len(value))])


def video_frame_id_tests(command, sequence, key, inter, record):
    # FFmpeg locates frame_id_numbers_present_flag at bit 49 in the closed
    # sequence. The minimal widths use two-bit deltas and three-bit IDs.
    bits = "".join(f"{b:08b}" for b in sequence).rstrip("0")
    assert bits[49] == "0"
    sequence = video_header_bits(bits[:49] + "1" + "0000000" + bits[50:])
    decoder, = request(command, "video_start", sequence)["values"]

    # In this key frame the two forced screen-content choices precede
    # frame_size_override_flag at offset seven. Save frame ID 7 in all slots.
    bits = "".join(f"{b:08b}" for b in key[:4])
    key = video_header_bits(bits[:7] + "111" + bits[7:])
    _, decoder = ok(request(command, "video_header", key, decoder, 0, 0), "Read")

    bits = "".join(f"{b:08b}" for b in inter[:(record["q"][-1] + 7) // 8])
    override = record["override_at"]
    first_ref = record["short_at"] + 1
    # Frame 0 references frame 7 through a delta of one, across ID wraparound.
    tail = "".join(bits[p:p + 3] + "00" for p in range(first_ref, first_ref + 21, 3)) + bits[first_ref + 21:]
    header = bits[:override] + "000" + bits[override:first_ref] + tail
    parsed, _ = ok(request(command, "video_header", video_header_bits(header), decoder, 0, 0), "Read")
    assert parsed["values"][-2:] == [bit + 17 for bit in record["q"][1:]]
    # A mismatched reference ID and a duplicate current ID each reject.
    delta = first_ref + 6
    mismatch = header[:delta] + "01" + header[delta + 2:]
    assert request(command, "video_header", video_header_bits(mismatch), decoder, 0, 0) == refused("MissingReference")
    duplicate = header[:override] + "111" + header[override + 3:]
    assert request(command, "video_header", video_header_bits(duplicate), decoder, 0, 0) == refused("Malformed")


def video_hidden_key_tests(command, payload, decoder, raster):
    # A hidden key frame may be shown later. Showing it refreshes all
    # eight slots and the same hidden key may only be shown once.
    bits = "".join(f"{b:08b}" for b in payload[:4])
    assert bits[:4] == "0001"
    hidden = video_header_bits(bits[:3] + "011" + bits[4:15] + "11111111" + bits[15:])
    coded, decoder = ok(request(command, "video_header", hidden, decoder, 0, 0), "Read")
    assert coded["values"][0]["values"][0] == variant("State", 0, False, True, True)
    frame = b"\x80"
    shown, decoder = ok(request(command, "video_header", frame, decoder, 0, 0), "Read")
    assert shown == variant("Existing", variant("ShowExisting", 0, 0, 4), raster)
    assert request(command, "video_header", frame, decoder, 0, 0) == refused("MissingReference")


def video_invalid_hint_test(command, payload, decoder, record):
    # The error-resilient header supplies eight order hints. Changing
    # slot zero's hint must expire the slot that all seven references use.
    bits = "".join(f"{b:08b}" for b in payload)
    index = record["hint_at"]
    assert bits[index:index + 7] == "0000000" and record["refs"] == [0] * 7
    changed = video_header_bits(bits[:index] + "0000001" + bits[index + 7:])
    assert request(command, "video_header", changed, decoder, 0, 0) == refused("MissingReference")


def video_packet(kind, payload):
    size = len(payload)
    encoded = bytearray((kind << 3 | 2,))
    while size >= 128:
        encoded.append((size & 127) | 128)
        size >>= 7
    encoded.append(size)
    return bytes(encoded) + payload


def video_picture_tests(command):
    # FFmpeg trace_headers marks the end of the uncompressed header.
    # Hashes address the tile data at the resulting byte boundary.
    count = 0
    for label in ("closed", "reordered", "resilient", "grain", "global"):
        data = (fixtures / f"av1-video-{label}.obu").read_bytes()
        frames = iter(json.loads((fixtures / f"av1-video-{label}.json").read_text())["frames"])
        position = 0
        while position < len(data):
            start = position
            kind, temporal, spatial, first, end, sized = request(command, "obu", data, position)["values"]
            assert start < first <= end <= len(data)
            position = end
            if kind == 1:
                decoder, = request(command, "open_video", data[first:end])["values"]
            if kind not in (3, 6):
                continue
            expected = next(frames)
            picture, after, end_of_picture = ok(request(command, "video_picture", data, decoder, start), "Read")
            assert end_of_picture == end
            if "existing" in expected:
                control, size, grain = picture["values"]
                assert picture["tag"] == "Existing" and grain == "None"
                assert control == variant("ShowExisting", *expected["existing"])
                assert after == decoder
            else:
                assert picture["tag"] == "Coded"
                prefix, tail, grain, tiles, directory = picture["values"]
                assert prefix["tag"] == "Coded" and tail["tag"] == "Tail" and tiles == 1
                _, filters, transform, motion, models, end_bits = tail["values"]
                known = expected["tail"]
                assert end_bits == known["bits"]
                assert transform == variant("Mode", *known["tx"])
                compound, skip, _, warp = motion["values"]
                assert [compound, skip, warp] == known["motion"]
                assert filters["values"][0]["values"][:4] == known["deblock"]
                start_tile, stop_tile = struct.unpack("<QQ", binary(directory))
                assert start_tile == first + (end_bits + 7) // 8 and stop_tile == end
                assert hashlib.sha256(data[start_tile:stop_tile]).hexdigest() == known["tile"]
                if "models" in known:
                    assert hashlib.sha256(binary(models)).hexdigest() == known["models"]
                if label == "grain":
                    assert grain["tag"] == "Model" and grain["values"][0] == known["seed"]
                    if expected["display"][0] == 0:
                        key_grain = grain
                    elif expected["tools"][-1] == 1:
                        video_grain_reuse_test(command, decoder, data[first:start_tile], data[start_tile:end], known, key_grain)
                else:
                    assert grain == "None"
                assert request(command, "video_picture", video_packet(6, data[first:start_tile]), decoder, 0) == refused("Malformed")
            decoder = after
            count += 1
        assert next(frames, None) is None
    assert count == 64
    video_split_picture_tests(command)


def video_grain_reuse_test(command, decoder, header, tile, known, key_model):
    fields = "".join(f"{value:08b}" for value in header)
    update = known["grain_update"]
    assert fields[update] == "1"
    # Use the saved model from slot zero and preserve the new seed.
    for slot in (0, 1):
        coded = video_packet(6, video_header_bits(fields[:update] + f"0{slot:03b}") + tile)
        result = request(command, "video_picture", coded, decoder, 0)
        if slot == 0:
            picture, _, _ = ok(result, "Read")
            assert picture["values"][2] == variant("Model", known["seed"], *key_model["values"][1:])
        else:
            assert result == refused("Malformed")


def video_split_picture_tests(command):
    # The equivalent standalone header and two tile groups use the
    # four-tile AVIF layout exercised by tile_group_tests.
    raw = (fixtures / "tiled.avif").read_bytes()[289:]
    decoder, = request(command, "open_video", raw[2:9])["values"]
    payload = raw[12:23]
    header = video_packet(3, payload[:-1] + bytes((payload[-1] | 1,)))
    first = b"\x22\x06\x88\x00\x00abc"
    last = b"\x22\x06\xd8\x00\x00def"
    coded = header + first + b"\x7a\x01\x80" + last
    picture, _, position = ok(request(command, "video_picture", coded, decoder, 0), "Read")
    assert picture["tag"] == "Coded" and position == len(coded)
    assert picture["values"][3] == 4
    positions = struct.iter_unpack("<QQ", binary(picture["values"][4]))
    assert [coded[a:b] for a, b in positions] == [b"a", b"bc", b"d", b"ef"]
    for invalid in (header + first, header + last, header + first + first, video_packet(3, payload) + first + last):
        assert request(command, "video_picture", invalid, decoder, 0) == refused("Malformed")


def reference_probabilities():
    # Tile defaults in AV1, ordered by the named syntax-element families.
    return [
        26828, 24035, 12031, 10640, 2901, 1198, 2070, 9166, 7499, 22475,
        4897, 1555, 4236, 8650, 904, 1444, 16973, 16751, 19647, 24773, 11014, 15087,
        29744, 30279, 31194, 31895, 26875, 30304,
        4946, 9468, 1503, 19891, 22441, 15160, 30731, 31059, 27544,
        2235, 1423, 17182, 15175, 30606, 30489,
        5284, 3865, 3128, 23152, 14173, 15270, 31774, 25120, 26710,
    ]


def reference_pair(pull, compound, above, left):
    # A missing neighbor is None, an intra neighbor has no reference tuple.
    neighbors = [refs for refs in (above, left) if refs is not None]
    paired = [refs for refs in neighbors if len(refs) == 2]
    singles = [refs for refs in neighbors if len(refs) != 2]

    def backward(refs):
        return bool(refs) and refs[0] >= 5

    def unidirectional(refs):
        return (refs[0] >= 5) == (refs[1] >= 5)

    def compare(group1, group2):
        first = sum(ref in group1 for refs in neighbors for ref in refs)
        second = sum(ref in group2 for refs in neighbors for ref in refs)
        return 1 + (first > second) - (first < second)

    def vote(base, width, column, first, second):
        return pull(base + width * compare(first, second) + column)

    ctx = 1
    if len(neighbors) == 1:
        ctx = 3 if paired else int(backward(neighbors[0]))
    elif len(neighbors) == 2:
        if not paired:
            ctx = int(backward(above) != backward(left))
        elif singles:
            ctx = 2 + (not singles[0] or backward(singles[0]))
        else:
            ctx = 4
    if not compound or not pull(ctx):
        if not vote(10, 6, 0, (1, 2, 3, 4), (5, 6, 7)):
            if not vote(10, 6, 2, (1, 2), (3, 4)):
                return 1 + vote(10, 6, 3, (1,), (2,)), 0
            return 3 + vote(10, 6, 4, (3,), (4,)), 0
        if vote(10, 6, 1, (5, 6), (7,)):
            return 7, 0
        return 5 + vote(10, 6, 5, (5,), (6,)), 0

    same = len(neighbors) == 2 and backward(above) == backward(left)
    if len(neighbors) == 1 and paired:
        ctx = 4 * unidirectional(paired[0])
    elif len(neighbors) < 2 or not above or not left:
        ctx = 1 + 2 * unidirectional(paired[0]) if paired else 2
    elif not paired:
        ctx = 1 + 2 * same
    elif singles:
        ctx = 3 + same if unidirectional(paired[0]) else 1
    else:
        directions = sum(unidirectional(refs) for refs in paired)
        ctx = 3 + ((above[0] == 5) == (left[0] == 5)) if directions == 2 else 2 * directions
    if pull(5 + ctx):
        first = (3 + vote(28, 3, 2, (3,), (4,)) if vote(28, 3, 0, (1, 2), (3, 4))
                 else 1 + vote(28, 3, 1, (1,), (2,)))
        second = 7 if vote(37, 2, 0, (5, 6), (7,)) else 5 + vote(37, 2, 1, (5,), (6,))
        return first, second
    if vote(43, 3, 0, (1, 2, 3, 4), (5, 6, 7)):
        return 5, 7
    if not vote(43, 3, 1, (2,), (3, 4)):
        return 1, 2
    return 1, 3 + vote(43, 3, 2, (3,), (4,))


def reference_bank(bits, state, cuts, update):
    bank = [[cut, 32768, 0] for cut in cuts]

    def pull(index):
        nonlocal state
        value, state, bank[index] = reference_symbol(bits, state, bank[index], update)
        return value

    def finish():
        return state, b"".join(struct.pack(">3H", *row) for row in bank)

    return pull, finish


def av1_range_start(data):
    bits = entropy_bits(data)
    return bits, (32768, 32767 ^ int(bits[:15], 2), 15)


def decoder_state(data):
    return tuple(data["values"][1:])


def video_reference_block_tests(command):
    from random import Random

    rng = Random(10916)
    coverage = set()
    neighbors = [None, (), (1,), (2,), (4,), (5,), (7,), (1, 2), (5, 7), (1, 6), (4, 5)]
    choices = {(ref, 0) for ref in range(1, 8)} | {(f, b) for f in range(1, 5) for b in range(5, 8)}
    choices |= {(1, 2), (1, 3), (1, 4), (5, 7)}

    def neighbor(refs):
        if refs is None:
            return "Missing"
        if not refs:
            return "Intra"
        return variant("Single" if len(refs) == 1 else "Pair", *refs)

    uniform = struct.pack(">3H", 16384, 32768, 0) * 52
    for case in range(240):
        data = rng.randbytes(12)
        above, left = rng.choices(neighbors, k=2)
        compound = case % 7 != 0
        update = case % 2 == 0
        use_defaults = case % 3 == 0
        cuts = reference_probabilities() if use_defaults else [16384] * 52
        bits, state = av1_range_start(data)
        pull, finish = reference_bank(bits, state, cuts, update)
        pair = reference_pair(pull, compound, above, left)
        result = request(command, "block_references", data, "" if use_defaults else {"bytes": uniform.hex()},
                         update, variant("Coded", compound), neighbor(above), neighbor(left))
        assert result["tag"] == "Refs", result
        first, second, decoder, bank = result["values"]
        assert (first, second) == pair and (decoder_state(decoder), binary(bank)) == finish()
        coverage.add(pair)
    assert coverage == choices, choices - coverage

    data = b"\xff\xff"
    fixed = request(command, "block_references", data, "", True, variant("Fixed", 2, 7), "Intra", "Missing")
    assert fixed["values"][:2] == [2, 7]
    assert decoder_state(fixed["values"][2]) == av1_range_start(data)[1]
    assert request(command, "block_references", data, "x", True, variant("Coded", True), "Missing", "Missing") == "Invalid"
    assert request(command, "block_references", data, "", True, variant("Fixed", 8, 0), "Missing", "Missing") == "Invalid"


def first_inter_mode(bits, state, compound, update):
    # Both spatial neighbors are missing and temporal motion is disabled.
    def pull(cdf):
        nonlocal state
        value, state, _ = reference_symbol(bits, state, [*cdf, 32768, 0], update)
        return value
    if compound:
        mode = 18 + pull((7760, 13823, 15808, 17641, 19156, 20666, 26891))
        index = pull((18945,)) if mode == 25 else int(mode in (19, 22, 23))
    elif not pull((24035,)):
        mode, index = 17, 0
    else:
        mode = 14 + pull((23974,)) if pull((2175,)) else 16
        index = int(mode == 15)
    return mode, index, state


def motion_delta(bits, state, precision, update, bank):
    def pull(key, *cdf):
        nonlocal state
        value, state, bank[key] = reference_symbol(bits, state, bank.get(key, [*cdf, 32768, 0]), update)
        return value

    joint = pull("joint", 4096, 11264, 19328)
    axes = []
    for mask in (2, 1):
        if not joint & mask:
            axes.append(0)
            continue
        sign = pull((mask, "sign"), 16384)
        kind = pull((mask, "class"), 28672, 30976, 31858, 32320, 32551, 32656, 32740, 32757, 32762, 32767)
        if not kind:
            whole = pull((mask, "class_zero"), 27648)
            probability = (16384, 24576, 26624) if whole == 0 else (12288, 21248, 24128)
            fraction_key = (mask, "fraction_class_zero", whole)
            high_probability = 20480
        else:
            whole = (1 << kind) + sum(pull((mask, "magnitude_bit", i), 128 * cut) << i for i, cut in
                                     enumerate((136, 140, 148, 160, 176, 192, 224, 234, 234, 240)[:kind]))
            probability = (8192, 17408, 21248)
            fraction_key = (mask, "fraction")
            high_probability = 16384
        fraction = 3 if precision == "Integer" else pull(fraction_key, *probability)
        high = pull((mask, "high", kind == 0), high_probability) if precision == "Eighth" else 1
        axes.append((1 - 2 * sign) * (8 * whole + 2 * fraction + high + 1))
    return variant("Coded", *axes), state


def video_first_motion_tests(command, name, expected_count, expected_vectors, vectors=False, tails=None, rebuild=None):
    data = (fixtures / name).read_bytes()
    position = inter_blocks = coded_vectors = 0
    previous_hints = [0] * 8
    rows = {
        2: [19132, 25510, 30392],
        4: [15597, 20929, 24571, 26706, 27664, 28821, 29601, 30571, 31902],
        8: [18462, 20920, 23124, 27647, 28227, 29049, 29519, 30178, 31544],
        16: [20137, 21547, 23078, 29566, 29837, 30261, 30524, 30892, 31724],
        32: [27899, 28219, 28529, 32484, 32539, 32619, 32639],
    }
    while position < len(data):
        obu = position
        kind, temporal, spatial, start, position, sized = request(command, "obu", data, position)["values"]
        if kind == 1:
            video, = request(command, "open_video", data[start:position])["values"]
            sequence = video["values"][0]["values"][0]
            superblock = 32 if sequence["values"][-2]["values"][1] >= 4 else 16
        if kind not in (3, 6):
            continue
        picture, video, _ = ok(request(command, "video_picture", data, video, obu), "Read")
        header, tail, _, count, directory = picture["values"]
        control, geometry, prediction, _, layout, _, slots, _, _ = header["values"]
        display, frame_tools, frame_refs, _ = control["values"]
        if tails is not None or rebuild:
            kind = display["values"][0]
            hints = bytes(previous_hints[slot] for slot in binary(slots))
            refresh = frame_refs["values"][int(kind not in (0, 2))]
            for slot in range(8):
                if refresh & (1 << slot):
                    previous_hints[slot] = frame_tools["values"][-1]
        if display["values"][0] != 1:
            continue
        segments, filters, _, tools, global_motion, _ = tail["values"]
        assert count == 1 and frame_refs["values"][0] == 7 and not prediction["values"][3]
        assert segments["values"][0]["values"][0] == "Disabled"
        assert filters["values"][2] == "None" and not tools["values"][1]
        first, end = struct.unpack("<QQ", binary(directory))
        bits, state = av1_range_start(data[first:end])
        update = not frame_tools["values"][0]
        result = request(command, "first_video_tile", data, directory, layout, superblock, update)
        assert result["tag"] == "Block", result
        x, y, width, height, decoder, _ = result["values"]

        def pull(cdf, adapt=update):
            nonlocal state
            value, state, _ = reference_symbol(bits, state, [*cdf, 32768, 0], adapt)
            return value

        side = superblock
        while side > 1:
            shape = pull(rows[side])
            if shape != 3:
                break
            side //= 2
        else:
            shape = 0
        extents = ((side, side), (side, side//2), (side//2, side), (0, 0), (side//2, side//2),
                   (side, side//2), (side//2, side//2), (side//2, side), (side, side//4), (side//4, side))
        assert (x, y, width, height) == (0, 0, *extents[shape]) and decoder_state(decoder) == state

        cdef = filters["values"][1]["values"][1]
        skip = pull((31671,))
        if not skip:
            for _ in range(cdef):
                pull((16384,), False)
        is_inter = bool(pull((806,)))
        flags = request(command, "video_block_flags", b"", decoder, update, cdef)
        assert flags["tag"] == "Flag"
        inter, decoder, _ = flags["values"]
        assert inter == is_inter and decoder_state(decoder) == state
        if not inter:
            continue
        inter_blocks += 1
        compound_allowed = tools["values"][0] and min(width, height) >= 2
        ref_pull, ref_finish = reference_bank(bits, state, reference_probabilities(), update)
        first, second = reference_pair(ref_pull, compound_allowed, None, None)
        state, refs = ref_finish()
        mode, index, state = first_inter_mode(bits, state, second != 0, update)
        precision = "Integer" if frame_tools["values"][2] else "Eighth" if prediction["values"][0] else "Quarter"
        d0, d1 = "Predicted", "Predicted"
        bank = {}
        if mode in (17, 21, 23, 25):
            d0, state = motion_delta(bits, state, precision, update, bank)
            coded_vectors += 1
        if mode in (20, 22, 25):
            d1, state = motion_delta(bits, state, precision, update, bank)
            coded_vectors += 1

        motion = request(command, "block_motion", b"", decoder, update, variant("Coded", compound_allowed), precision)
        assert motion["tag"] == "Motion", motion
        assert motion["values"][:6] == [first, second, mode, index, d0, d1]
        assert decoder_state(motion["values"][6]) == state and binary(motion["values"][7]["values"][0]) == refs
        if vectors or tails is not None or rebuild:
            mi_cols, mi_rows = (2 * ((n + 7) // 8) for n in geometry["values"][:2])
            scene = motion_scene(mi_cols, mi_rows)
            point = (x, y, width, height)
            signs = "\0" * 7
            projected = [
                reference_global(binary(global_motion), ref, point, precision) for ref in (first, second)
            ]
            expected = [v if delta == "Predicted" else tuple(a + b for a, b in zip(v, delta["values"], strict=True))
                        for v, delta in zip(projected, (d0, d1), strict=True)]
            decoded = request(command, "vector_block", b"", decoder, update, variant("Coded", compound_allowed),
                              scene, variant("Block", *point), variant("Models", global_motion, signs, precision))
            assert decoded["tag"] == "Decoded", decoded
            assert decoded["values"][:5] == [first, second, mode, index, motion_pair(*expected)]
            assert decoder_state(decoded["values"][5]) == state
            grid = binary(decoded["values"][7]["values"][0]["values"][-1])
            assert struct.unpack_from(">5B4h", grid) == (width, height, first, second, mode, *expected[0], *expected[1])
            if tails is not None or rebuild:
                switching = prediction["values"][1] == 4
                flags = sequence["values"][-2]["values"]
                config, = request(command, "inter_tools_config", hints, sequence, picture)["values"]
                expected = variant("Tools", bool(flags[2] & 16), variant("Tools", prediction["values"][2], frame_tools["values"][2],
                                   tools["values"][3]), variant("Tools", bool(flags[2] & 8), bool(flags[3] & 2)),
                                   variant("Switchable", bool(flags[2] & 2)) if switching else variant("Fixed", prediction["values"][1]),
                                   variant("References", global_motion, hints.decode(), frame_tools["values"][-1], 1 << flags[6]))
                assert config == expected
                result, after = verify_inter_tools(command, bits, state, decoded, update, config, variant("Block", *point),
                                                   (False, False, False, False), (None, None))
                if tails is not None:
                    tails.append((switching, state, after, result))
                if rebuild:
                    rebuild(command, hints, decoded, result, after, picture, variant("Block", *point), bool(skip), update)
    assert (inter_blocks, coded_vectors) == (expected_count, expected_vectors), (inter_blocks, coded_vectors)


def video_motion_tests(command):
    from random import Random

    video_reference_block_tests(command)
    video_first_motion_tests(command, "av1-video-resilient.obu", 7, 0)
    # libaom, random textured luma translated by (2, -2) pixels per frame,
    # error resilience on, lag and global motion off, one tile at 96 x 64.
    video_first_motion_tests(command, "av1-video-translating.obu", 3, 3)

    rng = Random(712)
    matched = 0
    for _ in range(900):
        data = rng.randbytes(24)
        bits, start = av1_range_start(data)
        pull, finish = reference_bank(bits, start, reference_probabilities(), True)
        first, second = reference_pair(pull, True, None, None)
        if not second:
            continue
        state, _ = finish()
        mode, index, state = first_inter_mode(bits, state, True, True)
        if mode != 25:
            continue
        bank = {}
        first_delta, state = motion_delta(bits, state, "Eighth", True, bank)
        second_delta, state = motion_delta(bits, state, "Eighth", True, bank)
        decoder = variant("State", {"bytes": data.hex()}, *start)
        motion = request(command, "block_motion", b"", decoder, True, variant("Coded", True), "Eighth")
        assert motion["values"][:6] == [first, second, mode, index, first_delta, second_delta]
        assert decoder_state(motion["values"][6]) == state
        matched += 1
        if matched == 6:
            break
    assert matched == 6

    for selection, expected in ((variant("Skip", 2, 5), [2, 5, 18]), (variant("Segment", 4, True), [4, 0, 16])):
        result = request(command, "block_motion", b"", decoder, True, selection, "Integer")
        assert result["values"][:6] == [*expected, 0, "Predicted", "Predicted"]
        assert result["values"][6] == decoder


def motion_pair(first, second=(0, 0)):
    return variant("Motion", variant("At", *first), variant("At", *second))


def motion_scene(width, height, cells=()):
    grid = bytearray(width * height * 13)
    for col, row, shape in cells:
        struct.pack_into(">5B4h", grid, 13 * (row * width + col), *shape)
    return variant("Frame", variant("Cells", 0, 0, width, height, {"bytes": grid.hex()}),
                   variant("Tile", 0, 0, width, height), width, height)


def motion_cell(first, mode, row, col, second=0, y1=0, x1=0):
    return 1, 1, first, second, mode, row, col, y1, x1


def found_vectors(command, scene, block, refs, signs, globals=((0, 0), (0, 0))):
    target = variant("References", *refs, motion_pair(*globals), False, False, "Eighth")
    result = request(command, "mv_stack", b"", scene, block, target, signs)
    assert result["tag"] == "Candidates", result
    entries, contexts = result["values"]
    return list(struct.iter_unpack(">4hH", binary(entries))), contexts


def reference_global(data, reference, block, precision):
    if reference == 0 or not data:
        return 0, 0
    kind, tx, ty, a, b, c, d = struct.unpack_from("<B6i", data, 25 * (reference - 1))
    if kind == 0:
        return 0, 0
    if kind == 1:
        motion = tx // 8192, ty // 8192
    else:
        col, row, width, height = block
        x, y = 4 * col + 2 * width - 1, 4 * row + 2 * height - 1
        terms = c * x + (d - 65536) * y + ty, (a - 65536) * x + b * y + tx
        denominator = 8192 if precision == "Eighth" else 16384
        motion = tuple((-1 if n < 0 else 1) * ((abs(n) + denominator // 2) // denominator)
                       * (denominator // 8192) for n in terms)
    if precision == "Integer":
        return tuple((-1 if n < 0 else 1) * ((abs(n) + 3) // 8) * 8 for n in motion)
    if precision == "Quarter":
        return tuple((-1 if n < 0 else 1) * (abs(n) // 2) * 2 for n in motion)
    return motion


def spatial_motion_tests(command):
    block = variant("Block", 6, 6, 2, 2)
    a = motion_cell(1, 17, -10, 14)
    b = motion_cell(1, 14, 20, 21)
    c = motion_cell(1, 14, 500, -800)
    d = motion_cell(1, 14, -40, 40)
    e = motion_cell(1, 14, 50, -50)
    f = motion_cell(1, 14, 60, 60)
    signs = "\0" * 4 + "\1" * 3
    scene = motion_scene(16, 16, ((6, 5, a), (7, 5, b), (5, 6, a), (5, 7, c), (8, 5, d),
                                  (5, 5, b), (7, 3, e), (3, 7, f), (7, 1, e)))
    entries, ctx = found_vectors(command, scene, block, (1, 0), signs)
    assert entries == [(20, 21, 0, 0, 646), (-10, 14, 0, 0, 644), (-40, 40, 0, 0, 644),
                       (448, -384, 0, 0, 642), (50, -50, 0, 0, 8), (60, 60, 0, 0, 4)]
    assert ctx == variant("Motion", 4, 0, 5, 7, "\0\0\0", 6)
    scene = motion_scene(16, 16, ((5, 5, b), (7, 3, e), (3, 7, f)))
    entries, ctx = found_vectors(command, scene, block, (1, 0), signs)
    assert entries == [(20, 21, 0, 0, 4), (50, -50, 0, 0, 4), (60, 60, 0, 0, 4)]
    assert ctx == variant("Motion", 1, 0, 2, 2, "\2\2\0", 3)
    scene = motion_scene(16, 16, ((6, 5, a), (7, 3, e)))
    entries, ctx = found_vectors(command, scene, block, (1, 0), signs)
    assert entries == [(-10, 14, 0, 0, 642), (50, -50, 0, 0, 4)]
    assert ctx == variant("Motion", 2, 0, 3, 3, "\1\0\0", 2)

    block = variant("Block", 4, 4, 2, 2)
    scene = motion_scene(12, 12, ((4, 3, motion_cell(1, 14, 10, -11)), (5, 3, motion_cell(6, 14, 30, 31)),
                                  (3, 4, motion_cell(5, 14, 20, 21)), (3, 5, motion_cell(2, 14, 40, 41))))
    entries, ctx = found_vectors(command, scene, block, (1, 5), signs)
    assert entries == [(10, -11, 20, 21, 2), (-30, -31, -10, 11, 2)]
    assert ctx == variant("Motion", 0, 0, 0, 0, "\2\0\0", 2)
    entries, ctx = found_vectors(command, scene, block, (1, 0), signs)
    assert entries == [(10, -11, 0, 0, 642), (-30, -31, 0, 0, 2)]
    assert ctx == variant("Motion", 3, 0, 3, 4, "\1\0\0", 2)
    p = motion_cell(1, 18, 10, -11, 5, 20, 21)
    scene = motion_scene(12, 12, ((4, 3, p), (5, 3, p)))
    entries, ctx = found_vectors(command, scene, block, (1, 5), signs)
    assert entries == [(10, -11, 20, 21, 644), (10, -11, 20, 21, 2)]
    assert ctx == variant("Motion", 3, 0, 3, 4, "\1\0\0", 2)
    scene = motion_scene(12, 12)
    entries, ctx = found_vectors(command, scene, block, (1, 5), signs, ((7, -8), (9, 10)))
    assert entries == [(7, -8, 9, 10, 2)] * 2
    assert ctx == variant("Motion", 0, 0, 0, 0, "\2\0\0", 2)
    entries, ctx = found_vectors(command, scene, block, (1, 0), signs)
    assert entries == [] and ctx == variant("Motion", 0, 0, 0, 0, "\0\0\0", 0)

    model = (struct.pack("<B6i", 1, -32768, 40960, 65536, 0, 0, 65536)
             + struct.pack("<B6i", 3, 8192, -16384, 67584, -2048, 4096, 61440)
             + bytes(125))
    origin = (3, 5, 4, 2)
    for precision in ("Integer", "Quarter", "Eighth"):
        for reference in (0, 1, 2, 3):
            vector = reference_global(model, reference, origin, precision)
            assert request(command, "global_vector", model, reference, variant("Block", *origin), precision) == (
                variant("Motion", variant("At", *vector), reference == 2))
    signed = request(command, "reference_signs", bytes((126, 127, 0, 1, 2, 62, 64)), 128, 127)
    assert binary(signed["values"][0]) == bytes((0, 0, 1, 1, 1, 1, 0))
    assert request(command, "reference_signs", b"", 0, 0) == variant("Some", "\0" * 7)

    # Force a single reference and use the second near candidate for NEWMV.
    # The returned grid is fed into a later block to test vector continuity.
    from random import Random
    scene = motion_scene(12, 12, ((0, 3, a), (1, 3, b)))
    block = variant("Block", 0, 4, 2, 2)
    frame = variant("Models", "", signs, "Eighth")
    selection = variant("Segment", 1, False)
    rng = Random(1837)
    for _ in range(128):
        data = rng.randbytes(24)
        bits, start = av1_range_start(data)
        is_reference, state, _ = reference_symbol(bits, start, [15339, 32768, 0], True)
        if is_reference:
            continue
        index, state, _ = reference_symbol(bits, state, [13104, 32768, 0], True)
        if index == 1:
            break
    else:
        raise AssertionError("expected coded second motion candidate")
    delta, state = motion_delta(bits, state, "Eighth", True, {})
    expected = tuple(a + b for a, b in zip((20, 21), delta["values"], strict=True))
    result = request(command, "vector_block", b"", variant("State", {"bytes": data.hex()}, *start), True, selection, scene, block, frame)
    assert result["tag"] == "Decoded", result
    assert result["values"][:5] == [1, 0, 17, 1, motion_pair(expected)]
    assert decoder_state(result["values"][5]) == state
    following, context = found_vectors(command, result["values"][7], variant("Block", 0, 6, 2, 2), (1, 0), signs)
    assert following[0] == (*expected, 0, 0, 644) and context["values"][0] == 2

    video_first_motion_tests(command, "av1-video-resilient.obu", 7, 0, vectors=True)
    video_first_motion_tests(command, "av1-video-translating.obu", 3, 3, vectors=True)


def relative_hint(left, right, period):
    return (left - right + period // 2) % period - period // 2


def project_motion(vector, numerator, denominator):
    factor = max(-31, min(numerator, 31)) * (16384 // denominator)
    def scale(component):
        scaled = (abs(component * factor) + 8192) // 16384
        return (-1 if component * factor < 0 else 1) * min(16383, scaled)
    return tuple(scale(component) for component in vector)


def temporal_field(width, height, cells):
    data = bytearray(5 * width * height)
    for (col, row), (reference, vector) in cells.items():
        struct.pack_into(">B2h", data, 5 * (row * width + col), reference, *vector)
    return variant("Grid", width, height, {"bytes": data.hex()})


def field_cells(field):
    kind = field["tag"]
    width, height, content = field["values"]
    data = binary(content)
    pitch = (width + 7) // 8
    assert len(data) == (320 * pitch * ((height + 7) // 8) if kind == "Grouped" else 5 * width * height)
    cells = {}
    for row in range(height):
        for col in range(width):
            if kind == "Grouped":
                byte = 320 * (pitch * (row // 8) + col // 8) + 5 * (8 * (row % 8) + col % 8)
            else:
                byte = 5 * (row * width + col)
            offset, dy, dx = struct.unpack_from(">B2h", data, byte)
            if offset:
                cells[col, row] = offset, (dy, dx)
    return cells


def reference_field(width, height, order, period, hints, sources):
    last, last2, backward, alt2, alt = sources
    expected = {}

    def build(source, slot, sign):
        if source is None:
            return 0
        kind, original, cols, rows, cells = source
        if kind not in (1, 3) or (cols, rows) != (width, height):
            return 0
        source_hint = hints[slot]
        distance = relative_hint(source_hint, order, period)
        if abs(distance) <= 31:
            for y in range(rows):
                for x in range(cols):
                    if (x, y) not in cells:
                        continue
                    ref, vector = cells[x, y]
                    offset = relative_hint(source_hint, original[ref - 1], period)
                    if not 1 <= offset <= 31:
                        continue
                    dy, dx = project_motion(vector, sign * distance, offset)
                    col = x + sign * (-1 if dx < 0 else 1) * (abs(dx) // 64)
                    row = y + sign * (-1 if dy < 0 else 1) * (abs(dy) // 64)
                    if (0 <= col < width and 0 <= row < height and row // 8 == y // 8
                        and (x // 8 - 1) * 8 <= col < (x // 8 + 2) * 8):
                        expected[col, row] = (offset, vector)
        return 1

    if last and last[1][6] != hints[3]:
        build(last, 0, -1)
    stamp = 1
    for src, slot in ((backward, 4), (alt2, 5), (alt, 6)):
        if stamp >= 0 and relative_hint(hints[slot], order, period) > 0:
            stamp -= build(src, slot, 1)
    if stamp >= 0:
        build(last2, 1, -1)
    return expected


def saved_motion(source):
    if source is None:
        return "Missing"
    kind, hints, width, height, cells = source
    return variant("Frame", kind, {"bytes": hints.hex()}, temporal_field(width, height, cells))


def temporal_projection_tests(command):
    width, height, order, period = 19, 11, 31, 128
    hints = bytes((29, 28, 27, 26, 33, 35, 37))

    def src(hint, cells, kind=1, cols=width, rows=height):
        return kind, bytes([hint - 1] * 7), cols, rows, cells

    last = src(29, {(8, 5): (1, (0, 64)), (12, 10): (1, (64, -32)), (15, 2): (1, (0, 0))})
    last2 = src(28, {(5, 5): (1, (0, 0)), (18, 8): (1, (0, 0))})
    bwd = src(33, {(8, 5): (1, (0, -64)), (17, 9): (1, (-64, 0))})
    alt2 = src(35, {(8, 5): (1, (0, -32)), (6, 5): (1, (0, 0))})
    alt = src(37, {(6, 5): (1, (0, 0)), (13, 3): (1, (0, 0))})
    no_last = (last[0], last[1][:6] + bytes((26,)), *last[2:])
    bad_shape = src(35, {}, cols=width - 1)
    blank = src(33, {})
    intra = src(37, {(13, 3): (1, (0, 0))}, kind=2)
    cases = ((last, last2, bwd, alt2, alt), (last, last2, bwd, bad_shape, intra),
             (no_last, last2, blank, None, alt), (last, last2, None, None, None))
    for sources in cases:
        expected = reference_field(width, height, order, period, hints, sources)
        value = variant("Sources", *map(saved_motion, sources))
        field = request(command, "motion_estimate", hints, width, height, order, period, value, width * height)
        assert field["tag"] == "Grouped" and field_cells(field) == expected
        assert request(command, "motion_estimate", hints, width, height, order, period, value, width * height - 1) == "Invalid"

    # Temporal samples extend the nearest stack before the far spatial scan.
    block = variant("Block", 6, 6, 2, 2)
    scene = motion_scene(16, 16, ((6, 5, motion_cell(1, 17, -10, 14)), (7, 3, motion_cell(1, 14, 50, -50))))
    target = variant("References", 1, 0, motion_pair((0, 0)), False, False, "Eighth")
    orders = {"bytes": bytes((19, 18, 17, 16, 22, 23, 24)).hex()}
    cells = {(2, 4): (1, (50, -50)), (4, 4): (1, (16, 1))}
    for origin in (False, True):
        if origin:
            cells[3, 3] = (1, (-10, 14))
        packed = variant("Grouped", *temporal_field(8, 8, cells)["values"])
        temporal = variant("Projected", packed, orders, 20, 128)
        entries, contexts = request(command, "mv_temporal_stack", b"", scene, block, target, "\0" * 7, temporal)["values"]
        assert list(struct.iter_unpack(">4hH", binary(entries))) == [
            (-10, 14, 0, 0, 642 + 2 * origin), (50, -50, 0, 0, 6), (16, 1, 0, 0, 2),
        ]
        assert contexts == variant("Motion", 2, int(not origin), 3, 3, "\1\2\0", 3)


def temporal_video_tests(command):
    # libaom, one 64x64 coding block per frame, moving luma texture, CDF
    # updates off, no global motion, and use_ref_frame_mvs on inter frames.
    content = (fixtures / "av1-video-temporal.obu").read_bytes()
    black = temporal_field(8, 8, {})
    history = variant("Slots", *(["Missing"] * 8))
    prior = [None] * 8
    offset = coded = used = 0
    vectors = set()
    while offset < len(content):
        obu = offset
        kind, _, _, start, offset, _ = request(command, "obu", content, offset)["values"]
        if kind == 1:
            video, = request(command, "open_video", content[start:offset])["values"]
            sequence = video["values"][0]["values"][0]
            period = 1 << sequence["values"][-2]["values"][6]
        if kind not in (3, 6):
            continue
        picture, video, _ = ok(request(command, "video_picture", content, video, obu), "Read")
        header, tail, _, tile_count, directory = picture["values"]
        control, _, prediction, _, layout, _, slot_map, _, _ = header["values"]
        display, tools, references, _ = control["values"]
        frame_type, order = display["values"][0], tools["values"][-1]
        assert tile_count == 1 and tools["values"][0]
        if frame_type == 0:
            mask = references["values"][0]
            saved = (0, bytes(7), 8, 8, {})
            saved_value = saved_motion(saved)
        else:
            assert frame_type == 1 and prediction["values"][3]
            assert tail["values"][0]["values"][0]["values"][0] == "Disabled"
            assert tail["values"][1]["values"][2] == "None" and tail["values"][3]["values"][:2] == [False, False]
            mask = references["values"][1]
            slots = binary(slot_map)
            hints = bytes(prior[slot][0] for slot in slots)
            sources = tuple(prior[slots[index]][1] for index in (0, 1, 4, 5, 6))
            field = reference_field(8, 8, order, period, hints, sources)
            temporal, signs = request(command, "motion_prepare", slots, history, 8, 8, order, period, 64)["values"]
            assert temporal["tag"] == "Projected" and binary(temporal["values"][1]) == hints
            assert field_cells(temporal["values"][0]) == field

            first, end = struct.unpack("<QQ", binary(directory))
            bits, state = av1_range_start(content[first:end])

            def pull(cdf):
                nonlocal state
                value, state, _ = reference_symbol(bits, state, [*cdf, 32768, 0], False)
                return value

            assert pull((20137, 21547, 23078, 29566, 29837, 30261, 30524, 30892, 31724)) == 0
            block = request(command, "first_video_tile", content, directory, layout, 16, False)
            assert block["values"][:4] == [0, 0, 16, 16] and decoder_state(block["values"][4]) == state
            skip = pull((31671,))
            cdef = tail["values"][1]["values"][1]["values"][1]
            if not skip:
                for _ in range(cdef):
                    pull((16384,))
            assert pull((806,)) == 1
            flags = request(command, "video_block_flags", b"", block["values"][4], False, cdef)
            assert flags["values"][0] and decoder_state(flags["values"][1]) == state

            ref_pull, finish = reference_bank(bits, state, reference_probabilities(), False)
            reference, second = reference_pair(ref_pull, False, None, None)
            state, _ = finish()
            assert second == 0 and prediction["values"][0]
            globals = binary(tail["values"][4])
            global_vector = reference_global(globals, reference, (0, 0, 16, 16), "Eighth")
            weights = {}
            zero = True
            for y in (0, 2, 4, 6):
                for x in (0, 2, 4, 6):
                    if (x, y) not in field:
                        continue
                    denominator, vector = field[x, y]
                    predicted = project_motion(vector, relative_hint(order, hints[reference - 1], period), denominator)
                    if x == y == 0:
                        zero = any(abs(a - b) >= 16 for a, b in zip(predicted, global_vector, strict=True))
                    if predicted in weights or len(weights) < 8:
                        weights[predicted] = weights.get(predicted, 0) + 2
            candidates = sorted(weights, key=lambda vector: -weights[vector])
            if pull((24035,)) == 0:
                mode = 17
            elif pull((1054 if zero else 2175,)) == 0:
                mode = 16
            else:
                mode = 14 + pull((23974,))
            index = int(mode == 15)
            if mode in (15, 17):
                end_index = min(index + 2, len(candidates) - 1)
                while index < end_index and pull((18945,)):
                    index += 1
            predicted = global_vector
            if mode != 16 and index < len(candidates):
                predicted = candidates[index]
                used += predicted != (0, 0)
            if mode == 17:
                delta, state = motion_delta(bits, state, "Eighth", False, {})
                predicted = tuple(a + b for a, b in zip(predicted, delta["values"], strict=True))

            region = variant("Block", 0, 0, 16, 16)
            result = request(command, "temporal_block", b"", flags["values"][1], variant("Coded", False), motion_scene(16, 16),
                             region, variant("Models", tail["values"][4], signs, "Eighth"), temporal)
            assert result["tag"] == "Decoded", result
            assert result["values"][:5] == [reference, 0, mode, index, motion_pair(predicted)]
            assert decoder_state(result["values"][5]) == state
            recorded = request(command, "motion_save_field", hints, black, region, reference, 0, motion_pair(predicted), order, period)
            expected = {(x, y): (reference, predicted) for x in range(8) for y in range(8)}
            if relative_hint(hints[reference - 1], order, period) >= 0 or any(abs(n) > 4095 for n in predicted):
                expected = {}
            assert field_cells(recorded) == expected
            saved = (1, hints, 8, 8, expected)
            saved_value = variant("Frame", 1, {"bytes": hints.hex()}, recorded)
            coded += 1
            vectors.add(predicted)
        history = request(command, "motion_save_history", b"", history, mask, order, saved_value)
        for slot in range(8):
            if mask & (1 << slot):
                prior[slot] = (order, saved)
    assert (coded, used, vectors) == (6, 4, {(16, -16)})


def temporal_motion_tests(command):
    temporal_projection_tests(command)
    temporal_video_tests(command)


def inter_tool_cdfs():
    flat = lambda *values: [[v, 32768, 0] for v in values]
    large = lambda rows: [[*row, 32768, 0] for row in rows]
    intra_flags = flat(26887, 27597, 30237)
    intra_modes = large(((1875, 11082, 27332), (2473, 9996, 26388), (4238, 11537, 25926)))
    intra_masks = flat(20036, 24957, 26704, 27530, 29564, 29444, 26872)
    motion = large(((10923, 21845),) * 3 + (
        (7651, 24760), (4738, 24765), (5391, 25528), (19419, 26810), (5123, 23606), (11606, 24308),
        (26260, 29116), (20360, 28062), (21679, 26830), (29516, 30701), (28898, 30397), (30878, 31335),
        (32507, 32558), (10923, 21845), (10923, 21845), (28799, 31390), (26431, 30774), (28973, 31594), (29742, 31203),
    )) + flat(16384, 16384, 16384, 10437, 9371, 9301, 17432, 14423, 15142, 25817, 22823, 22083, 30128, 31014, 31560, 32638,
              16384, 16384, 23664, 20901, 24008, 26879)
    compound = flat(26607, 22891, 18840, 24594, 19934, 22674, 18244, 12865, 7053, 13259, 9334, 4644,
                    23431, 13171, 11470, 9770, 9100, 8233, 6172, 11820, 7701)
    filters = large(((31935, 32720), (5568, 32719), (422, 2938), (28244, 32608), (31206, 31953), (4862, 32121),
                     (770, 1152), (20889, 25637), (31910, 32724), (4120, 32712), (305, 2247), (27403, 32636),
                     (31022, 32009), (2963, 32093), (601, 943), (14969, 21398)))
    wedges = large((
        (2438, 4440, 6599, 8663, 11005, 12874, 15751, 18094, 20359, 22362, 24127, 25702, 27752, 29450, 31171),
        (806, 3266, 6005, 6738, 7218, 7367, 7771, 14588, 16323, 17367, 18452, 19422, 22839, 26127, 29629),
        (2779, 3738, 4683, 7213, 7775, 8017, 8655, 14357, 17939, 21332, 24520, 27470, 29456, 30529, 31656),
        (1684, 3625, 5675, 7108, 9302, 11274, 14429, 17144, 19163, 20961, 22884, 24471, 26719, 28714, 30877),
        (1142, 3491, 6277, 7314, 8089, 8355, 9023, 13624, 15369, 16730, 18114, 19313, 22521, 26012, 29550),
        (2742, 4195, 5727, 8035, 8980, 9336, 10146, 14124, 17270, 20533, 23434, 25972, 27944, 29570, 31416),
        (1727, 3948, 6101, 7796, 9841, 12344, 15766, 18944, 20638, 22038, 23963, 25311, 26988, 28766, 31012),
        (154, 987, 1925, 2051, 2088, 2111, 2151, 23033, 23703, 24284, 24985, 25684, 27259, 28883, 30911),
        (1135, 1322, 1493, 2635, 2696, 2737, 2770, 21016, 22935, 25057, 27251, 29173, 30089, 30960, 31933),
    ))
    return intra_flags + intra_modes + intra_masks, motion, compound, filters, wedges


inter_shapes = ((1, 1), (1, 2), (2, 1), (2, 2), (2, 4), (4, 2), (4, 4), (4, 8), (8, 4), (8, 8),
                (8, 16), (16, 8), (16, 16), (16, 32), (32, 16), (32, 32), (1, 4), (4, 1), (2, 8), (8, 2), (4, 16), (16, 4))


def reference_inter_tools(bits, state, frame, shape, motion, feature_values, neighbors, update):
    intra, motion_table, compound_table, filters, wedges = inter_tool_cdfs()
    enabled, variation, mixtures, filter_config, references = frame["values"]
    switchable, integer, allow_warp = variation["values"]
    masked_allowed, joint = mixtures["values"]
    models, hints, order, period = references["values"]
    first, second, mode = motion
    skip, overlap, samples, scaled = feature_values
    def symbol(bank, index):
        nonlocal state
        value, state, bank[index] = reference_symbol(bits, state, bank[index], update)
        return value
    def literal():
        nonlocal state
        value, state, _ = reference_symbol(bits, state, [16384, 32768, 0], False)
        return bool(value)
    data = binary(models)
    types = [data[(i - 1) * 25] if i and data else 0 for i in (first, second)]
    large = min(inter_shapes[shape]) >= 2
    wedge_shapes = list(range(3, 10)) + [18, 19]
    blend, variant_mode, group, index = "Single", "Simple", 0, 1
    if enabled and not skip and not second and 3 <= shape <= 9:
        context = 0 if shape <= 5 else 1 if shape <= 8 else 2
        if symbol(intra, context):
            kind = symbol(intra, 3 + context)
            mask = variant("Wedge", symbol(wedges, wedge_shapes.index(shape))) if symbol(intra, 6 + shape - 3) else "Smooth"
            blend = variant("InterIntra", kind, mask)
    if (switchable and large and overlap and not (skip or second or blend != "Single")
        and not (mode in (16, 24) and not integer and types[0] > 1)):
        full = allow_warp and samples and not (integer or scaled)
        variant_mode = ("Simple", "Obmc", "Warp")[symbol(motion_table, shape + (0 if full else 22))]
    if second:
        mixture = "Average"
        if not skip:
            if masked_allowed:
                votes = sum(n[4] if n[1] else 3 * (n[0] == 7) for n in neighbors if n)
                group = symbol(compound_table, min(votes, 5))
            if group:
                wedge_slot = wedge_shapes.index(shape) if shape in wedge_shapes else None
                if wedge_slot is not None and symbol(compound_table, 12 + wedge_slot) == 0:
                    choice = symbol(wedges, wedge_slot)
                    mixture = variant("Wedge", choice, literal())
                else:
                    mixture = variant("Difference", literal())
            elif joint:
                orders = binary(hints)
                equal = not period or abs(relative_hint(orders[first - 1], order, period)) == abs(relative_hint(orders[second - 1], order, period))
                votes = sum(n[5] if n[1] else n[0] == 7 for n in neighbors if n)
                index = symbol(compound_table, 6 + 3 * equal + votes)
                mixture = "Average" if index else "Distance"
        blend = variant("Compound", mixture)
    filter_types = [filter_config["values"][0]] * 2
    if filter_config["tag"] == "Switchable":
        filter_types = [0, 0]
        if (not skip and variant_mode != "Warp"
            and (not large or mode not in (16, 24) or types[0] == 1 or (mode == 24 and types[1] == 1))):
            dual, = filter_config["values"]
            for axis in range(2 if dual else 1):
                votes = {n[2 + axis] for n in neighbors if n and first in n[:2]} - {3}
                category = votes.pop() if len(votes) == 1 else 3
                filter_types[axis] = symbol(filters, 8 * axis + 4 * bool(second) + category)
            if not dual:
                filter_types[1] = filter_types[0]
    prediction = variant("Tools", blend, variant_mode, *filter_types, variant("Inter", first, second, *filter_types, group, index))
    banks = [b"".join(struct.pack(f">{len(row)}H", *row) for row in bank)
             for bank in (intra, motion_table, compound_table, filters, wedges)]
    return prediction, state, banks


def verify_inter_tools(command, bits, state, decoded, update, frame, block, features, neighbors):
    # The reference reader walks the four syntax families in bitstream order.
    shape = inter_shapes.index(tuple(block["values"][2:]))
    motion = decoded["values"][:3]
    expected, after, banks = reference_inter_tools(bits, state, frame, shape, motion, features, neighbors, update)
    edges = variant("Around", *(variant("Inter", *n) if n else "Missing" for n in neighbors))
    parsed = request(command, "inter_tools", b"", decoded, update, frame, block, variant("Available", *features), edges)
    assert parsed["tag"] == "Block", parsed
    prediction, decoder, models = parsed["values"]
    assert prediction == expected and decoder_state(decoder) == after and list(map(binary, models["values"])) == banks
    return prediction, after


def inter_tools_tests(command):
    from random import Random
    rng = Random(14932)
    needed = {"Single", "InterIntraSmooth", "InterIntraWedge", "Average", "Distance", "Difference", "Wedge", "Simple", "Obmc", "Warp"}
    coverage = set()
    distinct_axes = False
    for case in range(840):
        data = rng.randbytes(32)
        bits, start = av1_range_start(data)
        style = case % 7
        shape = rng.choice((3, 5, 6, 8, 9, 18, 19) if style not in (5, 6) else (1, 3, 10, 16))
        first = rng.randrange(1, 8)
        second = first % 7 + 1 if style in (1, 2) else 0
        mode = 18 if second else 16 if style == 5 else 17
        translated = [0] * 175
        translated[25 * (first - 1)] = case % 3 if mode == 16 else 0
        orders = bytes((9, 8, 7, 6, 11, 12, 13))
        interpolation = variant("Fixed", case % 4) if case % 11 == 0 else variant("Switchable", case % 2 == 0)
        frame = variant("Tools", style == 0, variant("Tools", style in (3, 4), style == 4, True),
                        variant("Tools", style == 1, style in (1, 2)), interpolation,
                        variant("References", {"bytes": bytes(translated).hex()}, {"bytes": orders.hex()}, 10, 128))
        features = (style == 6, True, True, style == 4)
        if case % 4 == 0:
            neighbors = ((first, 0, 1, 2, 0, 1), (7, 0, 2, 1, 0, 1))
        elif case % 4 == 1:
            neighbors = ((first, first % 7 + 1, 2, 0, 1, 1), (first % 7 + 1, first, 0, 1, 0, 0))
        else:
            neighbors = (None, None)
        expected, _, _ = reference_inter_tools(bits, start, frame, shape, (first, second, mode), features, neighbors, bool(case % 2))
        blend, variant_mode = expected["values"][:2]
        category = "Single"
        if isinstance(blend, dict):
            if blend["tag"] == "InterIntra":
                category = "InterIntra" + ("Smooth" if blend["values"][1] == "Smooth" else "Wedge")
            else:
                mixture, = blend["values"]
                category = mixture if isinstance(mixture, str) else mixture["tag"]
        axes_differ = expected["values"][2] != expected["values"][3]
        if case < 140 or category not in coverage or variant_mode not in coverage or (axes_differ and not distinct_axes):
            decoder = variant("State", {"bytes": data.hex()}, *start)
            decoded = variant("Decoded", first, second, mode, 0, motion_pair((0, 0)), decoder,
                              variant("Banks", "", "", ""), motion_scene(1, 1))
            block = variant("Block", 0, 0, *inter_shapes[shape])
            verify_inter_tools(command, bits, start, decoded, bool(case % 2), frame, block, features, neighbors)
            distinct_axes = distinct_axes or axes_differ
        coverage.update((category, variant_mode))
        if case >= 140 and needed <= coverage and distinct_axes:
            break
    assert needed <= coverage, needed - coverage
    assert distinct_axes

    # libaom with CDF updates disabled and different subpixel shifts across
    # the image. Four inter frame headers select switchable interpolation.
    observed = []
    video_first_motion_tests(command, "av1-video-inter-tools.obu", 7, 7, tails=observed)
    assert len(observed) == 7
    assert sum(switched and after != before for switched, before, after, prediction in observed) == 4
    assert all(prediction["values"][:4] == ["Single", "Simple", 0, 0]
               for switched, before, after, prediction in observed)


def inter_luma_tests(command):
    # A skipped inter block keeps its 4x4 transforms for reconstruction. The
    # neighboring split context uses the skipped block's width or height.
    for skip in (False, True):
        below = request(command, "inter_neighbor_transform", bytes(8), skip, False)
        right = request(command, "inter_neighbor_transform", bytes(8), skip, True)
        assert binary(below["values"][4]) == bytes([4 if skip else 1]) * 4
        assert binary(right["values"][5]) == bytes([2 if skip else 1]) * 2

    block = variant("Block", 8, 4, 5, 3, "\x10" * 8, "\x10" * 4, False)
    grid = bytes((2, 2, 2, 2, 1, 1, 1, 1)) * 4
    units, = request(command, "inter_tx_units", grid, block, False)["values"]
    assert binary(units) == bytes((0, 0, 2, 4, 0, 1, 4, 2, 1))
    large = variant("Block", 32, 32, 32, 32, "\x10" * 32, "\x10" * 32, False)
    units, = request(command, "inter_tx_units", bytes((4,)) * 1024, large, False)["values"]
    assert binary(units) == bytes((0, 0, 4, 16, 0, 4, 0, 16, 4, 16, 16, 4))
    units, = request(command, "inter_tx_units", bytes(32), block, True)["values"]
    assert binary(units) == bytes(n for y in range(3) for x in range(5) for n in (x, y, 0))
    units, = request(command, "inter_tx_units", bytes(1024), large, True)["values"]
    assert binary(units) == bytes(
        n for cy in (0, 16) for cx in (0, 16)
        for y in range(cy, cy + 16) for x in range(cx, cx + 16) for n in (x, y, 0)
    )

    left = sample_bytes(100 + n for n in range(64))
    right = sample_bytes(200 + n for n in range(64))
    left_ref = variant("Plane", {"bytes": left.hex()}, 8, 8)
    right_ref = variant("Plane", {"bytes": right.hex()}, 8, 8)
    pixels = request(command, "predict_inter_pixels", b"", left_ref, right_ref, variant("Plane", 8, 8, 10, False, False),
                     variant("Block", 0, 0, 8, 8), motion_pair((0, 0)), variant("Tools", variant("Compound", "Average"),
                     "Simple", 0, 0, variant("Inter", 1, 5, 0, 0, 0, 1)), variant("Order", 7, 0, 0, 0))
    assert binary(pixels["values"][0]) == sample_bytes(150 + n for n in range(64))

    # Independent dav1d output from a libaom clip with loop filtering, CDEF,
    # and restoration disabled. Motion prediction starts from the decoded
    # reference plane, so this checks prediction plus coefficients together.
    source = zlib.decompress((fixtures / "av1-video-inter-pixels-y.z").read_bytes())
    width, height = 128, 96
    stride = width * height
    assert len(source) == 5 * stride
    frames = [source[first:first + stride] for first in range(0, len(source), stride)]
    cases = []

    def rebuild(command, hints, decoded, tools, after, picture, block, skip, update):
        header, coding, _, _, _ = picture["values"]
        control, geom, _, _, _, quant, _, _, _ = header["values"]
        order = control["values"][1]["values"][-1]
        _, filters, tx, *_ = coding["values"]
        assert geom["values"][:2] == [width, height]
        assert filters["values"][0]["values"][:4] == [0, 0, 0, 0]
        assert not any(binary(filters["values"][1]["values"][2])) and filters["values"][2] == "None"
        first, second, _, _, vectors, decoder, _, _ = decoded["values"]
        assert second == 0 and tools["values"][:2] == ["Single", "Simple"]
        previous = hints[first - 1]
        ref = {"bytes": sample_bytes(frames[previous]).hex()}
        col, row, w, h = block["values"]
        start_x, start_y, bw, bh = 4 * col, 4 * row, 4 * w, 4 * h
        region = variant("Block", start_x, start_y, bw, bh)
        predicted = request(command, "predict_inter_pixels", b"", variant("Plane", ref, width, height), "Missing",
                            variant("Plane", width, height, 8, False, False), region, vectors, tools, variant("Order", 7, order, previous, 0))
        assert predicted["tag"] == "Samples"
        plane = binary(predicted["values"][0])
        qindex = quant["values"][0]
        tx_mode, reduced = tx["values"]
        window = variant("Block", w, h, w, h, "\x10" * w, "\x10" * h, update)
        result = request(command, "reconstruct_inter_luma", plane, variant("State", decoder["values"][0], *after),
                         variant("Strips", "\0" * (width // 4), "\0" * (height // 4)), col, row, window, tx_mode,
                         variant("Frame", 8, qindex, quant, reduced, False, skip, update))
        assert result["tag"] == "Pixels", result
        pixels, transforms, kinds, next_decoder, _, _, _ = result["values"]
        expected = sample_bytes(frames[order][y * width + x]
                                for y in range(start_y, start_y + bh) for x in range(start_x, start_x + bw))
        assert binary(pixels) == expected, (order, (bw, bh), skip, binary(transforms).hex(), binary(kinds).hex())
        assert (binary(pixels) == plane) == skip
        if skip:
            assert decoder_state(next_decoder) == after
        cases.append((order, skip))

    video_first_motion_tests(command, "av1-video-inter-pixels.obu", 4, 4, rebuild=rebuild)
    assert cases == [(1, False), (2, True), (3, True), (4, True)]


def inter_color_fixture(command, name, side, coded_vectors, adapt, sampling=(True, True), warp_orders=()):
    # The streams were encoded by libaom with the three in-loop filters
    # disabled. The reference frames and expected YUV are dav1d's output.
    source = zlib.decompress((fixtures / (name + ".z")).read_bytes())
    sx, sy = sampling
    cw, ch = side >> sx, side >> sy
    ysize = side * side
    uvsize = cw * ch
    stride = ysize + 2 * uvsize
    assert len(source) == 5 * stride
    frames = []
    for offset in range(0, len(source), stride):
        frames.append(tuple(sample_bytes(source[start:end]) for start, end in (
            (offset, offset + ysize),
            (offset + ysize, offset + ysize + uvsize),
            (offset + ysize + uvsize, offset + stride),
        )))
    cases = []
    warped = []

    def rebuild(command, hints, decoded, tools, after, picture, block, skip, update):
        header, coding, _, _, _ = picture["values"]
        control, geom, _, _, _, quant, _, _, _ = header["values"]
        order = control["values"][1]["values"][-1]
        _, filters, tx, _, global_motion, _ = coding["values"]
        assert geom["values"][:2] == [side, side]
        assert filters["values"][0]["values"][:4] == [0, 0, 0, 0]
        assert not any(binary(filters["values"][1]["values"][2])) and filters["values"][2] == "None"
        first, second, mode, _, vectors, decoder, _, _ = decoded["values"]
        assert second == 0 and tools["values"][:2] == ["Single", "Simple"]
        assert not skip and update == adapt
        global_models = binary(global_motion)
        integer = control["values"][1]["values"][2]
        if mode == 16 and global_models and global_models[25 * (first - 1)] > 1 and not integer:
            warped.append(order)
        previous = hints[first - 1]
        col, row, w, h = block["values"]
        assert [col, row, 4 * w, 4 * h] == [0, 0, side, side]
        predictions = []
        contexts = []
        for channel, ref in enumerate(frames[previous]):
            uv = channel > 0
            plane_width, plane_height = (cw, ch) if uv else (side, side)
            result = request(command, "predict_inter_frame_pixels", b"", variant("Plane", {"bytes": ref.hex()}, side, side), "Missing",
                             variant("Plane", side, side, 8, uv and sx, uv and sy), variant("Block", 0, 0, plane_width, plane_height),
                             vectors, tools, variant("Order", 7, order, previous, 0), variant("Models", mode, global_motion, integer))
            assert result["tag"] == "Samples", result
            predictions.append(binary(result["values"][0]))
            contexts.append(variant("Strips", "\0" * (plane_width // 4), "\0" * (plane_height // 4)))
        qindex = quant["values"][0]
        assert qindex > 0
        tx_mode, reduced = tx["values"]
        window = variant("Block", w, h, w, h, "\x10" * w, "\x10" * h, update)
        result = request(command, "reconstruct_inter_block", predictions[0],
                         *({"bytes": item.hex()} for item in predictions[1:]),
                         variant("State", decoder["values"][0], *after), variant("Planes", *contexts), col, row, window, tx_mode,
                         variant("Frame", 8, qindex, quant, reduced, False, skip, update), variant("Color", sx, sy))
        assert result["tag"] == "Pixels", result
        planes, transforms, kinds, next_decoder, _, _, next_contexts = result["values"]
        assert planes["tag"] == "Planes"
        actual = tuple(binary(p) for p in planes["values"])
        for channel, (got, want) in enumerate(zip(actual, frames[order])):
            assert got == want, (name, order, channel, hashlib.sha256(got).hexdigest(), hashlib.sha256(want).hexdigest())
        assert decoder_state(next_decoder) != after
        assert next_contexts["tag"] == "Planes"
        cases.append((order, tuple(p != a for p, a in zip(predictions, actual))))

    video_first_motion_tests(command, name + ".obu", 4, coded_vectors, rebuild=rebuild)
    assert [order for order, _ in cases] == [1, 2, 3, 4]
    assert all(any(changes[channel] for _, changes in cases) for channel in range(3)), cases
    assert tuple(warped) == warp_orders


def inter_color_tests(command):
    def units(width, height, cols, rows, col, row, sx, sy, lossless, x, y):
        window = variant("Block", width, height, cols, rows, "", "", False)
        result = request(command, "inter_chroma_units", b"", col, row, window, False, sx, sy, lossless, x, y)
        assert result["tag"] == "Leaves", result
        values = binary(result["values"][0])
        return list(zip(values[::3], values[1::3], values[2::3]))

    assert units(32, 32, 31, 29, 0, 0, True, True, False, 16, 16) == [(8, 8, 3)]
    assert units(32, 32, 31, 29, 0, 0, False, False, False, 16, 16) == [(16, 16, 3), (24, 16, 3), (16, 24, 3), (24, 24, 3)]
    assert units(32, 32, 17, 17, 0, 0, False, False, False, 16, 16) == [(16, 16, 3)]
    assert units(1, 1, 1, 1, 0, 1, True, True, True, 0, 0) == []
    assert units(1, 1, 1, 1, 1, 1, True, True, True, 0, 0) == [(0, 0, 0)]
    assert units(8, 8, 7, 7, 0, 0, True, False, True, 0, 0) == [(x, y, 0) for y in range(7) for x in range(4)]

    decoder = variant("State", "", 32768, 0, 15)
    luma_context = variant("Strips", "\x01\x02", "\x03\x04")
    chroma_context = variant("Strips", "\x05", "\x06")
    contexts = variant("Planes", luma_context, chroma_context, chroma_context)
    quant = variant("Values", 0, variant("Delta", 0, 0, 0, 0, 0), "None")
    window = variant("Block", 1, 1, 1, 1, "\x10", "\x10", False)
    settings = variant("Frame", 8, 0, quant, False, True, True, False)
    samples = sample_bytes(range(16))
    for sampling in ("Mono", variant("Color", True, True)):
        pixels = request(command, "reconstruct_inter_block", samples, "", "", decoder, contexts, 0, 1, window, 0, settings, sampling)
        assert pixels["tag"] == "Pixels", pixels
        planes, _, _, next_decoder, _, _, next_contexts = pixels["values"]
        assert tuple(binary(p) for p in planes["values"]) == (samples, b"", b"")
        assert next_decoder == decoder
        assert next_contexts == variant("Planes", variant("Strips", "\0\x02", "\x03\0"), chroma_context, chroma_context)

    inter_color_fixture(command, "av1-video-inter-color", 64, 4, adapt=False)
    inter_color_fixture(command, "av1-video-inter-color-128", 128, 4, adapt=True)
    inter_color_fixture(command, "av1-video-inter-color-422", 64, 4, adapt=True, sampling=(True, False))
    inter_color_fixture(command, "av1-video-inter-color-444", 64, 4, adapt=True, sampling=(False, False))


def warp_tests(command):
    # Q16 cases from the AV1 equations include clipped reference coordinates
    # and output tiles that are smaller than 8x8 along both edges.
    models = variant("Affine", -82000, -114700, 67456, -640, 640, 67456)
    digests = (
        (8, False, False, "877214130deb36ae6cef17415de7698132feeae54e802632f2297f03d107ae94",
         "d0ec65ca90640772d996e92b8345206c4bce981c30ae246782d964ca82f37f3e"),
        (10, True, False, "9a458ff47b56eaa6caa1180959567ff84a9ade32b1bcc1b325abf45bd503e3ec",
         "abf28100193506f7ee2c167c27f9c6f70a2261c9c4dddb740367e96e5392c5ee"),
        (12, True, True, "5f8c081a36202534c13814d9eb860d812d55043ff3d28915a0789d39550b5c84",
         "028a1e3c90788ab84a5c3965b4c83838f209998ff9c6d8ba016926028ec5fbf8"),
    )
    for depth, sx, sy, single, compound in digests:
        source = sample_bytes((37 * x * x + 29 * x * y + 71 * y + 3 * x) % (1 << depth) for y in range(17) for x in range(21))
        for mixing, expected in ((False, single), (True, compound)):
            prediction = request(command, "warp_samples", source, 21, 17, variant("At", 0, 0, 13, 11, depth, sx, sy, mixing), models)
            assert prediction["tag"] == "Some", prediction
            assert hashlib.sha256(binary(prediction["values"][0])).hexdigest() == expected

    refs = bytearray(175)
    struct.pack_into("<B6i", refs, 25, 2, -64000, 90400, 67104, -640, 640, 67104)
    struct.pack_into("<B6i", refs, 100, 3, 61172, -34817, 64768, 1664, -896, 66624)
    packed = {"bytes": refs.hex()}
    left = variant("Plane", {"bytes": sample_bytes((23 * i * i + 79 * i + 456) % 4096 for i in range(1024)).hex()}, 32, 32)
    right = variant("Plane", {"bytes": sample_bytes((13 * i * i + 67 * i + 3323) % 4096 for i in range(1024)).hex()}, 32, 32)
    dest = variant("Plane", 32, 32, 12, False, False)
    block = variant("Block", 9, 11, 16, 16)
    vectors = motion_pair((0, 0), (0, 0))

    def picture(frame, mixture="Average", current=dest, region=block):
        tools = variant("Tools", variant("Compound", mixture), "Simple", 0, 0, variant("Inter", 2, 5, 0, 0, 0, 1))
        result = request(command, "predict_inter_frame_pixels", b"", left, right, current, region, vectors, tools,
                         variant("Order", 7, 3, 2, 13), frame)
        assert result["tag"] == "Samples", result
        return binary(result["values"][0])

    affine = variant("Models", 24, packed, False)
    assert hashlib.sha256(picture(affine)).hexdigest() == "c2e4b64964c1a25aef9189e30a0f7cd3cf3a1373bea8fc22d846d0d699999bf8"
    assert hashlib.sha256(picture(affine, "Distance")).hexdigest() == "6e1b1d065dfa86e12c08dc5cfaf2a347b412de19357d3627453fd44996b82ce2"
    assert picture(variant("Models", 24, packed, True)) == picture("Translation")
    assert picture(variant("Models", 23, packed, False)) == picture("Translation")
    smaller = variant("Block", 9, 11, 4, 16)
    assert picture(affine, region=smaller) == picture("Translation", region=smaller)
    resized = variant("Plane", 28, 32, 12, False, False)
    assert picture(affine, current=resized) == picture("Translation", current=resized)
    struct.pack_into("<i", refs, 25 + 13, 12000)
    struct.pack_into("<i", refs, 100 + 13, 12000)
    assert picture(variant("Models", 24, {"bytes": refs.hex()}, False)) == picture("Translation")

    inter_color_fixture(command, "av1-video-inter-global-warp", 128, 0, adapt=True, warp_orders=(1, 4))


def local_warp_tests(command):
    from random import Random

    def scene(rectangles):
        return motion_scene(16, 16, (
            (x, y, (w, h, first, second, 17, vy, vx, 0, 0))
            for col, row, w, h, first, second, vx, vy in rectangles
            for y in range(row, row + h) for x in range(col, col + w)
        ))

    def evidence(grid, block):
        answer = request(command, "local_motion_evidence", b"", grid, block, 1, variant("At", 11, -8))
        assert answer["tag"] == "Neighbors"
        overlap, samples = answer["values"]
        return overlap, list(struct.iter_unpack("<4i", binary(samples)))

    block = variant("Block", 8, 6, 4, 4)
    vicinity = scene((
        (8, 4, 2, 2, 1, 0, -7, 11),
        (10, 4, 2, 2, 1, 0, -4, 16),
        (4, 4, 4, 4, 1, 0, -10, 12),
        (4, 8, 4, 2, 2, 0, -9, 11),
        (12, 4, 2, 2, 1, 0, -4, 16),
    ))
    assert evidence(vicinity, block) == (True, [
        (280, 152, 273, 163), (344, 152, 340, 168), (184, 184, 174, 196), (408, 152, 404, 168),
    ])
    # The wide block above covers both corners. The left-side reference is
    # compound, so it supplies overlap without contributing a warp sample.
    covered = scene(((0, 4, 16, 2, 1, 0, -8, 11), (0, 6, 4, 2, 1, 3, -8, 11), (0, 8, 4, 2, 2, 0, -8, 11)))
    assert evidence(covered, variant("Block", 4, 6, 4, 4)) == (True, [(248, 152, 240, 163)])
    far = scene(((8, 4, 2, 2, 1, 0, 512, -512), (10, 4, 2, 2, 1, 0, 513, -513)))
    assert evidence(far, block) == (True, [(280, 152, 792, -360)])
    none = scene(((8, 4, 4, 2, 2, 0, -8, 11),))
    assert evidence(none, block) == (True, [])
    assert evidence(motion_scene(16, 16), block) == (False, [])
    bounded = variant("Frame", vicinity["values"][0], variant("Tile", 8, 6, 16, 16), 16, 16)
    assert evidence(bounded, block) == (False, [])
    many = scene(((x, 7, 1, 1, 1, 0, -8, 11) for x in range(16)))
    assert evidence(many, variant("Block", 0, 8, 16, 8)) == (True, [
        (32*x + 8, 232, 32*x, 243) for x in range(8)
    ])

    frame = variant("Tools", False, variant("Tools", True, False, True), variant("Tools", False, False),
                    variant("Switchable", True), variant("References", "", "", 0, 0))
    motion = motion_pair((11, -8))
    edges = variant("Around", "Missing", "Missing")
    affine = variant("Affine", -88509, 109785, 67280, -1453, 1133, 63476)
    expected_fit = variant("Model", affine, 1728, -1472, 1088, -2048)

    def coded(grid, features, wanted, update):
        rng = Random(518)
        for _ in range(100):
            coded = rng.randbytes(32)
            bits, start = av1_range_start(coded)
            expected, after, banks = reference_inter_tools(bits, start, frame, 6, (1, 0, 17), features, (None, None), update)
            if expected["values"][1] == wanted:
                current = variant("Decoded", 1, 0, 17, 0, motion, variant("State", {"bytes": coded.hex()}, *start),
                                  variant("Banks", "", "", ""), grid)
                parsed = request(command, "spatial_inter_tools", b"", current, update, frame, block, features[0], features[3], edges)
                assert parsed["tag"] == "Block", parsed
                prediction, end, models, fit = parsed["values"]
                assert prediction == expected and decoder_state(end) == after
                assert list(map(binary, models["values"])) == banks
                return current, parsed, fit
        raise AssertionError((features, wanted))

    for update in (False, True):
        current, parsed, fit = coded(vicinity, (False, True, True, False), "Warp", update)
        assert fit == expected_fit
    for grid, features, wanted in (
        (none, (False, True, False, False), "Obmc"),
        (motion_scene(16, 16), (False, False, False, False), "Simple"),
        (vicinity, (False, True, True, True), "Obmc"),
    ):
        assert coded(grid, features, wanted, True)[2] == "Invalid"

    for depth, uv, digest in (
        (8, False, "c2d9722ba97db6e14c3a74be3e7b5e27be5212087ad0f48dd611866b790bfc20"),
        (8, True, "5d6933a06de1f7418e1f852208d0fb867848de34effa4ebd4642727870074180"),
        (10, True, "f592e5251c2eba502a02a6e4df0fad1771e25fe063e7ad0188ca751ddb670ef9"),
    ):
        side = 32 if uv else 64
        source = sample_bytes((13*x*x + 27*y*y + 11*x*y) % (1 << depth) for y in range(side) for x in range(side))
        dest = variant("Plane", 64, 64, depth, uv, uv)
        region = variant("Block", *((16, 12, 8, 8) if uv else (32, 24, 16, 16)))
        result = request(command, "predict_spatial_inter", source, 64, 64, dest, region, current, parsed, frame)
        assert result["tag"] == "Samples", result
        assert hashlib.sha256(binary(result["values"][0])).hexdigest() == digest

    current, parsed, fit = coded(far, (False, True, True, False), "Warp", True)
    assert fit == "Invalid"
    actual = request(command, "predict_spatial_inter", source, 64, 64, dest, region, current, parsed, frame)
    tools = parsed["values"][0]["values"]
    tools = variant("Tools", tools[0], "Simple", *tools[2:])
    expected = request(command, "predict_inter_pixels", b"", variant("Plane", {"bytes": source.hex()}, 64, 64), "Missing",
                       dest, region, motion, tools, variant("Order", 1, 0, 0, 0))
    assert actual == expected and actual["tag"] == "Samples"


def av1_video_fixture(stem, w, h, sx, sy, depth=8, frame_count=5):
    stream = (fixtures / (stem + ".obu")).read_bytes()
    raw = zlib.decompress((fixtures / (stem + ".z")).read_bytes())
    sample_width = 1 if depth == 8 else 2
    ysize = sample_width * w * h
    uvsize = sample_width * ((w + sx) >> sx) * ((h + sy) >> sy)
    stride = ysize + 2 * uvsize
    assert len(raw) == frame_count * stride
    frames = []
    for offset in range(0, len(raw), stride):
        next_u = offset + ysize
        next_v = next_u + uvsize
        frames.append(tuple(sample_bytes(p) if depth == 8 else p for p in (
            raw[offset:next_u], raw[next_u:next_v], raw[next_v:offset+stride],
        )))
    return stream, frames


def inter_inputs(command, stream, frames, w, h, subsampling):
    sx, sy = subsampling
    position = 0
    slots = [0] * 8
    while position < len(stream):
        obu = position
        kind, _, _, start, position, _ = request(command, "obu", stream, position)["values"]
        if kind == 1:
            video, = request(command, "open_video", stream[start:position])["values"]
            sequence = video["values"][0]["values"][0]
            assert sequence["values"][-1]["values"][3:5] == [sx, sy]
        if kind not in (3, 6):
            continue
        picture, video, _ = ok(request(command, "video_picture", stream, video, obu), "Read")
        header, _, _, _, _ = picture["values"]
        control, geom, _, _, _, quant, indices, _, _ = header["values"]
        display, frame_tools, frame_refs, _ = control["values"]
        frame_type = display["values"][0]
        order = frame_tools["values"][-1]
        hints = bytes(slots[slot] for slot in binary(indices))
        refresh = frame_refs["values"][int(frame_type not in (0, 2))]
        for slot in range(8):
            if refresh & (1 << slot):
                slots[slot] = order
        qindex = quant["values"][0]
        if frame_type == 0:
            initial_qindex = qindex
        if frame_type != 1:
            continue
        assert geom["values"][:2] == [w, h]
        primary = frame_refs["values"][0]
        assert primary == 7 or frame_tools["values"][0]
        refs = variant("Slots", *(variant("Picture", w, h, variant("Planes", *({"bytes": p.hex()} for p in frames[i]))) for i in hints))
        model_qindex = qindex if primary == 7 else initial_qindex
        yield order, sequence, picture, hints, refs, model_qindex, primary, frame_tools["values"][0]


def inter_tile_fixture(command, stem, w, h, partitions, mixed_orders=(), subsampling=(True, True)):
    sx, sy = subsampling
    stream, frames = av1_video_fixture(stem, w, h, sx, sy)
    ysize = w * h
    observed = []
    mixed = []
    for order, sequence, picture, hints, refs, model_qindex, primary, cdf_disabled in inter_inputs(
            command, stream, frames, w, h, subsampling):
        header, _, _, count, _ = picture["values"]
        layout = header["values"][4]
        cols, rows, _, _, xs, ys, *_ = layout["values"]
        assert count == cols * rows
        xs, ys = ([4 * n for n, in struct.iter_unpack(">H", binary(positions))] for positions in (xs, ys))
        sizes = []
        for ordinal in range(count):
            col, row = ordinal % cols, ordinal // cols
            x, y = xs[col], ys[row]
            right, bottom = min(w, xs[col + 1]), min(h, ys[row + 1])
            limit = (right - x) * (bottom - y)
            picture_args = (sequence, picture, ordinal, {"bytes": hints.hex()}, refs, model_qindex)
            result = request(command, "inter_tile", stream, *picture_args, limit)
            assert result["tag"] == "Pixels", (stem, order, ordinal, result)
            pixels, _, models, blocks = result["values"]
            sizes.append(blocks)
            if mixed_orders:
                assert primary == 7 and not cdf_disabled
                # Four size-group intra luma CDFs end in observation counters.
                # Reference-choice counters show ordinary inter leaves even if the
                # intra counter hit its saturation limit.
                modes = binary(models["values"][-1]["values"][0])
                references = binary(models["values"][2]["values"][0])
                assert len(modes) == 2216 and len(references) == 312
                intra = sum(int.from_bytes(modes[i:i + 2], "big") for i in range(2130, 2216, 28))
                assert intra <= blocks
                if intra and any(references[5::6]):
                    mixed.append(order)
            for channel, (got, expected) in enumerate(zip(pixels["values"], frames[order])):
                subx, suby = channel > 0 and sx, channel > 0 and sy
                stride_bytes = 2 * ((w + subx) >> subx)
                x1, x2 = 2 * (x >> subx), 2 * ((right + subx) >> subx)
                y1, y2 = y >> suby, (bottom + suby) >> suby
                region = b"".join(expected[at * stride_bytes + x1:at * stride_bytes + x2] for at in range(y1, y2))
                assert binary(got) == region, (stem, order, ordinal, channel)
        if order == 1:
            assert request(command, "inter_tile", stream, *picture_args, limit - 1) == variant("Failed", "OutputLimit")
            assert request(command, "inter_tile", stream, sequence, picture, count, {"bytes": hints.hex()}, refs, model_qindex, ysize) == variant("Failed", "Invalid")
        observed.append((order, tuple(sizes)))
    assert observed == list(enumerate(partitions, 1)), observed
    assert mixed == list(mixed_orders), mixed


def inter_tile_tests(command):
    # Local warp uses the already decoded block in the neighboring superblock.
    inter_tile_fixture(command, "av1-video-inter-local-warp", 128, 64, ((2,),) * 4)
    inter_tile_fixture(command, "av1-video-inter-global-warp", 128, 128, ((1,),) * 4)
    inter_tile_fixture(command, "av1-video-inter-partitions", 128, 64, ((14,), (14,), (15,), (16,)))
    inter_tile_fixture(command, "av1-video-inter-adaptive-tile", 128, 64, ((48,), (47,), (85,), (60,)))
    inter_tile_fixture(command, "av1-video-inter-superblock-rows", 128, 128, ((4,),) * 4)
    inter_tile_fixture(command, "av1-video-inter-tile-grid", 128, 128, ((1, 1, 1, 1),) * 4)
    # Mixed prediction with frozen CDFs, then with per-tile adaptation enabled.
    inter_tile_fixture(command, "av1-video-mixed-intra", 128, 64, ((2,),) * 4)
    inter_tile_fixture(command, "av1-video-mixed-intra-adaptive", 128, 64, ((18,), (13,), (18,), (15,)),
                       mixed_orders=(1, 2, 3, 4))
    # A padded tile must return only visible luma and chroma samples.
    inter_tile_fixture(command, "av1-video-inter-odd", 119, 61, ((23,), (27,), (22,), (29,)))
    # Every leaf is 4x4. Chroma is shared across both axes in 4:2:0, or across columns in 4:2:2.
    inter_tile_fixture(command, "av1-video-shared-chroma-420", 128, 64, ((512,),) * 4, mixed_orders=(1, 2, 3, 4))
    inter_tile_fixture(command, "av1-video-shared-chroma-422", 128, 64, ((512,),) * 4,
                       mixed_orders=(1, 2, 3, 4), subsampling=(True, False))
    # Variable partitions, switchable dual-axis filters and per-block single/compound selection.
    inter_tile_fixture(command, "av1-video-shared-chroma-switchable", 128, 64, ((252,), (223,), (239,), (277,)))
    # Frames 2 and 4 signal skip mode with the zero-based reference pair (0, 3).
    inter_tile_fixture(command, "av1-video-shared-chroma-skip", 128, 64, ((143,), (153,), (138,), (152,)),
                       mixed_orders=(1, 2, 3, 4))


def inter_frame_fixture(command, stem, w, h, tiles, deblocks, cdef_indices, restoration=(), depth=8, subsampling=(True, True)):
    sx, sy = subsampling
    stream, frames = av1_video_fixture(stem, w, h, sx, sy, depth)
    observed = []
    observed_deblocks = []
    observed_cdef = []
    observed_restoration = []
    for order, sequence, picture, hints, refs, model_qindex, _, _ in inter_inputs(
            command, stream, frames, w, h, subsampling):
        _, coding, _, count, _ = picture["values"]
        assert count == tiles
        loop, cdef, units, _ = coding["values"][1]["values"]
        if any(loop["values"][:4]):
            observed_deblocks.append(order)
        if cdef["values"][1] > 0:
            observed_cdef.append(order)
        if units != "None":
            observed_restoration.append((order, *units["values"]))
        args = sequence, picture, {"bytes": hints.hex()}, refs, model_qindex
        decoded = request(command, "inter_frame_pixels", stream, *args, w * h)
        assert decoded["tag"] == "Pixels", (stem, order, decoded)
        assert decoded["values"][:6] == [w, h, depth, False, sx, sy]
        samples, _, blocks = decoded["values"][6:]
        assert blocks > 0 and tuple(map(binary, samples["values"])) == frames[order], (stem, order)
        if order == 1:
            assert request(command, "inter_frame_pixels", stream, *args, w * h - 1) == variant("Failed", "OutputLimit")
        observed.append(order)
    assert observed == [1, 2, 3, 4]
    assert observed_deblocks == list(deblocks)
    assert observed_cdef == list(cdef_indices)
    assert observed_restoration == list(restoration)


def inter_frame_tests(command):
    # Compare reference pixels with dav1d after all active in-loop filters.
    inter_frame_fixture(command, "av1-video-deblocked", 128, 64, 1, (1, 2, 3, 4), ())
    inter_frame_fixture(command, "av1-video-cdef", 128, 64, 1, (), (4,))
    inter_frame_fixture(command, "av1-video-loop-filter-grid", 128, 128, 4, (1, 2, 3, 4), (4,))
    inter_frame_fixture(command, "av1-video-loop-filter-odd", 119, 61, 1, (1, 2, 3, 4), ())
    inter_frame_fixture(command, "av1-video-restoration-wiener", 128, 64, 1, (1, 2, 3, 4), (4,),
                        ((3, 0, 2, 0, 256, 256), (4, 2, 0, 0, 256, 256)))
    # One luma restoration unit covers all four tiles.
    inter_frame_fixture(command, "av1-video-restoration-grid", 128, 128, 4, (1, 2, 3, 4), (4,),
                        ((1, 2, 0, 0, 256, 256), (4, 2, 0, 0, 256, 256)))
    inter_frame_fixture(command, "av1-video-restoration-sgr", 128, 96, 1, (), (4,),
                        tuple((order, 3, 0, 0, 256, 256) for order in (1, 2, 3, 4)))
    # A second luma unit starts at the superblock boundary at x=256.
    inter_frame_fixture(command, "av1-video-restoration-sgr-units", 389, 131, 1, (1, 2, 3, 4), (1, 2, 3, 4),
                        ((1, 3, 3, 3, 256, 256), (2, 0, 3, 3, 256, 256),
                         (3, 0, 3, 3, 256, 256), (4, 0, 3, 3, 256, 256)))
    inter_frame_fixture(command, "av1-video-restoration-422-10", 135, 141, 1, (1, 2, 3, 4), (1, 2, 3, 4),
                        ((1, 3, 3, 0, 256, 256), (2, 0, 3, 3, 256, 256),
                         (3, 0, 3, 3, 256, 256), (4, 0, 3, 3, 256, 256)),
                        depth=10, subsampling=(True, False))


def video_legacy_motion(state):
    count = 0
    for saved in state["values"][1]["values"]:
        if saved == "Missing":
            continue
        movement = binary(saved["values"][2])
        if movement and movement[0] >= 128:
            assert len(movement) >= 16
            packed = bytes((movement[0] - 128,)) + movement[1:8] + movement[16:]
            saved["values"][2] = {"bytes": packed.hex()}
            count += 1
    return count


def video_stream_fixture(command, stem, width, height, replay=None, frame_count=5, hidden_orders=(), repeated_orders=(),
                         depth=8, legacy_motion=False, check_inter_limit=False,
                         display_orders=None, expected_segment_ids=()):
    stream, frames = av1_video_fixture(stem, width, height, True, True, depth=depth, frame_count=frame_count)
    orders = range(frame_count) if display_orders is None else display_orders
    expected = [(order, order in repeated_orders, pixels) for order, pixels in zip(orders, frames, strict=True)]
    if replay is not None:
        # The fixture uses no frame IDs or presentation-time fields. Slot N
        # holds inter frame N. dav1d displays these same saved samples again.
        stream += bytes((0x12, 0, 0x1A, 1, 0x88 | replay << 4))
        expected.append((replay, True, frames[replay]))
    limit = width * height
    initial = request(command, "video_begin", b"")
    assert request(command, "video_next", stream, 0, initial, limit - 1) == variant("Failed", "OutputLimit")
    state = initial
    position = 0
    remaining = iter(expected)
    hidden = []
    legacy_fields = 0
    segment_ids = set()
    steps = len(expected) + len(hidden_orders)
    for ordinal in range(steps):
        if ordinal == 1 and check_inter_limit:
            assert request(command, "video_next", stream, position, state, limit - 1) == variant("Failed", "OutputLimit")
        decoded = request(command, "video_next", stream, position, state, limit)
        assert decoded["tag"] == "Frame", (stem, ordinal, decoded)
        image, display, state, next_offset = decoded["values"]
        assert position < next_offset <= len(stream)
        assert image["tag"] == "Raster" and image["values"][:6] == [width, height, depth, False, True, True]
        if legacy_motion and ordinal + 1 < steps:
            legacy_fields += video_legacy_motion(state)
        if expected_segment_ids:
            slots = state["values"][1]["values"]
            for snapshot in slots:
                if not isinstance(snapshot, dict) or snapshot["tag"] != "Segmented":
                    continue
                grid = snapshot["values"][3]
                assert grid["tag"] == "Cells"
                assert grid["values"][:4] == [0, 0, width // 4, height // 4]
                cells = binary(grid["values"][4])
                assert len(cells) == limit // 16 and all(cell < 16 for cell in cells)
                segment_ids.update(cell % 8 for cell in cells)
        position = next_offset
        assert display["tag"] == "Output"
        if not display["values"][1]:
            assert display["values"][2:] == [False, "None"]
            hidden.append(display["values"][0])
            continue
        order, repeated, pixels = next(remaining)
        assert display == variant("Output", order, True, repeated, "None")
        assert tuple(map(binary, image["values"][6]["values"])) == pixels, (stem, order)
    assert hidden == list(hidden_orders) and next(remaining, None) is None
    assert set(expected_segment_ids) <= segment_ids, (stem, segment_ids)
    assert not legacy_motion or legacy_fields > 0
    assert request(command, "video_next", stream, position, state, limit) == variant("End", state, len(stream))
    assert request(command, "video_next", stream, -1, initial, limit) == variant("Failed", "Invalid")
    assert request(command, "video_next", stream, 0, initial, -1) == variant("Failed", "Invalid")
    pos = 0
    while pos < len(stream):
        start = pos
        kind, _, _, _, pos, _ = request(command, "obu", stream, pos)["values"]
        if kind in (3, 6):
            assert request(command, "video_next", stream, start, initial, limit) == variant("Failed", "MissingSequence")
            break
    else:
        raise AssertionError("fixture contains no coded picture")


def video_stream_headers(command, stem, expected_motion, expected_geometry=None):
    data = (fixtures / (stem + ".obu")).read_bytes()
    position = 0
    motion_orders = []
    geometry = []
    while position < len(data):
        kind, _, _, start, end, _ = request(command, "obu", data, position)["values"]
        if kind == 1:
            decoder, = request(command, "open_video", data[start:end])["values"]
        elif kind in (3, 6):
            picture, decoder, end = ok(request(command, "video_picture", data, decoder, position), "Read")
            if picture["tag"] == "Coded":
                header, coding, *_ = picture["values"]
                control, raster, prediction, *_ = header["values"]
                if prediction["tag"] == "Inter" and prediction["values"][-1]:
                    motion_orders.append(control["values"][1]["values"][-1])
                coded, _, width, _, _, denominator = raster["values"]
                restoration = coding["values"][1]["values"][2]
                geometry.append((coded, width, denominator, restoration != "None"))
        position = end
    assert motion_orders == list(expected_motion), (stem, motion_orders)
    if expected_geometry is not None:
        assert geometry == expected_geometry, (stem, geometry)


def video_delta_q_tests(command):
    # libaom deltaq-mode=4 with adaptive CDFs, inherited primary references,
    # and reordered inter frames. The reference is all dav1d display pixels.
    video_stream_fixture(command, "av1-video-delta-q", 128, 96, frame_count=24,
                         hidden_orders=(16, 8, 4, 2, 6, 12, 10, 14, 23, 19, 21),
                         repeated_orders=(2, 4, 6, 8, 10, 12, 14, 16, 19, 21),
                         check_inter_limit=True)

    baseline = binary(request(command, "default_video_cdf", b""))
    assert hashlib.sha256(baseline).hexdigest() == "5f1b015ae5b8999da7a3608fbfdaed72edb8f04ccbb85f81b9d8ef0f35fa6a25"
    row = bytes.fromhex("6e007d787fa580000004")
    for contents, expected in ((baseline, baseline), (baseline + row, baseline + row[:-2] + bytes(2))):
        restored = request(command, "inherited_video_cdf", contents)
        assert restored["tag"] == "Some" and binary(restored["values"][0]) == expected
    assert request(command, "inherited_video_cdf", baseline + row[:-1]) == "None"
    assert request(command, "inherited_video_cdf", baseline + row + bytes(1)) == "None"


def video_delta_lf_tests(command):
    # libaom deltaq-mode=3:delta-lf-mode=1, with masked compound disabled.
    # Adapted contexts survive reordering. Frame 17 exercises Delta-LF with
    # a zero V strength, which must leave the V plane out of deblocking.
    video_stream_fixture(command, "av1-video-delta-lf", 128, 96, frame_count=24,
                         hidden_orders=(16, 8, 4, 2, 6, 12, 10, 14, 22, 19),
                         repeated_orders=(2, 4, 6, 8, 10, 12, 14, 16, 19),
                         check_inter_limit=True)
    baseline = binary(request(command, "default_video_cdf", b""))
    rows = [struct.pack(">5H", 28160 - i, 32120, 32677, 32768, i + 1) for i in range(6)]
    saved = baseline + b"".join(rows)
    restored = request(command, "inherited_video_cdf", saved)
    assert restored["tag"] == "Some"
    assert binary(restored["values"][0]) == baseline + b"".join(row[:-2] + bytes(2) for row in rows)
    assert request(command, "inherited_video_cdf", saved[:-1]) == "None"
    assert request(command, "inherited_video_cdf", saved + bytes(1)) == "None"


def video_masked_prediction_tests(command):
    # libaom encoded one stream with difference-weighted compound and one
    # with wedge compound. The latter uses a moving diagonal foreground.
    video_stream_fixture(command, "av1-video-difference-mask", 128, 96, frame_count=24,
                         hidden_orders=(16, 8, 4, 2, 6, 12, 10, 14, 22, 19),
                         repeated_orders=(2, 4, 6, 8, 10, 12, 14, 16, 19),
                         check_inter_limit=True)
    video_stream_fixture(command, "av1-video-wedge-mask", 128, 96, frame_count=24,
                         hidden_orders=(7, 3, 5, 13, 10, 22, 17, 15, 19),
                         repeated_orders=(3, 5, 10, 15, 17, 19))


def video_segmentation_tests(command):
    # These libaom streams use deterministic synthetic inputs. The dav1d
    # reference retains all output samples in display order, including replays.
    video_stream_fixture(command, "av1-video-segments-10bit", 192, 96, frame_count=24, depth=10,
                         hidden_orders=(16, 8, 4, 2, 6, 12, 10, 14, 23, 19, 21),
                         repeated_orders=(2, 4, 6, 8, 10, 12, 14, 16, 19, 21, 23),
                         check_inter_limit=True, expected_segment_ids=(0, 1))
    video_stream_fixture(command, "av1-video-segments-skip", 128, 96, frame_count=16,
                         expected_segment_ids=(0, 1))
    video_stream_fixture(command, "av1-video-segments-mixed", 16, 240, frame_count=12,
                         display_orders=(0,) * 12, expected_segment_ids=(0, 2))


def video_stream_tests(command):
    video_segmentation_tests(command)
    video_delta_q_tests(command)
    video_delta_lf_tests(command)
    video_masked_prediction_tests(command)
    # Both encodes enable CDF adaptation and use primary references after the key.
    video_stream_fixture(command, "av1-video-inherited-cdf", 128, 96, replay=2)
    # The initial CDF comes from tile 3 of the key. Subsequent selected tiles switch between 2 and 3.
    video_stream_fixture(command, "av1-video-inherited-grid", 128, 128)
    # Hidden inter pictures are saved in decode order and displayed by show_existing_frame.
    video_stream_fixture(command, "av1-video-inherited-reordered", 128, 96, frame_count=24,
                         hidden_orders=(16, 8, 4, 2, 6, 12, 10, 14, 23, 19, 21),
                         repeated_orders=(2, 4, 6, 8, 10, 12, 14, 16, 19, 21))
    # Compare temporal-motion streams against dav1d with multiple tiles and reordered frames.
    video_stream_headers(command, "av1-video-temporal-cdf", (1, 2, 3, 4))
    video_stream_fixture(command, "av1-video-temporal-cdf", 128, 96, legacy_motion=True)
    video_stream_headers(command, "av1-video-temporal-grid", (1, 2, 3, 4))
    video_stream_fixture(command, "av1-video-temporal-grid", 128, 128)
    video_stream_headers(command, "av1-video-temporal-reordered",
                         (16, 8, 4, 2, 1, 3, 6, 5, 7, 12, 10, 9, 11, 14, 13, 15,
                          23, 19, 17, 18, 21, 20, 22, 23))
    video_stream_fixture(command, "av1-video-temporal-reordered", 128, 96, frame_count=24,
                         hidden_orders=(16, 8, 4, 2, 6, 12, 10, 14, 23, 19, 21),
                         repeated_orders=(2, 4, 6, 8, 10, 12, 14, 16, 19, 21))
    # The coded frame widths used for motion projection differ from the reference raster widths.
    cases = (
        ("av1-video-superres", 128, 96, 8, [(93, 128, 11, False)] * 5),
        ("av1-video-superres-10", 128, 96, 10, [(79, 128, 13, False)] * 5),
        ("av1-video-superres-key", 128, 96, 8, [(93, 128, 11, False)] + [(128, 128, 8, False)] * 4),
        ("av1-video-superres-restored", 320, 256, 8, [(233, 320, 11, True)] * 3 + [(233, 320, 11, False)] * 2),
    )
    for name, width, height, depth, geometry in cases:
        video_stream_headers(command, name, (4, 2, 1, 3), geometry)
        video_stream_fixture(command, name, width, height, hidden_orders=(4, 2), repeated_orders=(2, 4), depth=depth,
                             check_inter_limit=True)


def inter_prediction_tests(command):
    # AV1 block-inter equations evaluated independently for all four filters,
    # edge extension, scaled strides, small blocks and signed compound samples.
    cases = (
        (32, 32, 9, 9, 1024, 1024, 0, 0, 8, False,
         "ebf818f59cf4dc2e0c9d564953bb5b3d4c466d83d19e4d757cb67ce64d1e61bd"),
        (-700, 355, 7, 6, 1090, 1200, 0, 1, 8, False,
         "fa564610c2020b7b8d1639d43b78687759f4d806fdb5e79cb8ab352e5c849ce5"),
        (3102, 6027, 7, 8, 1662, 1055, 2, 1, 8, False,
         "c3936a5482e2c7de0c9ce40866fa287621fb9820647dbeec57c5ec48c3b0bada"),
        (-580, -70, 5, 7, 1024, 1024, 3, 3, 8, False,
         "d03e423cd423b7cfecee288b2a571cb64d1030e29c814b20ec0b2a1e77f12f0c"),
        (1728, 704, 4, 4, 532, 2048, 0, 1, 10, False,
         "f3a0b1f923530c4ee6ed930a1b438b33d563c15bf5ef9a726998d47984ddbe40"),
        (1453, 800, 4, 3, 2048, 64, 2, 3, 12, False,
         "f928ed7e044e18facdf1dd55e94f50dc134f94c1cb2c05f329670509a8dbe2a4"),
        (3968, -670, 4, 6, 1024, 1024, 1, 2, 12, True,
         "66db88feb0a87cbd8b7a2a07e79f7d9c6b518ec5890b4db0c2312fc31cbdfec7"),
        (576, 880, 7, 4, 1024, 1024, 3, 1, 10, True,
         "43ee8b847a4e225a7a8e077b772afcfe79a1ab1f7a384e4294f6a51d34ca78a5"),
        (-300, -765, 8, 7, 1039, 677, 2, 2, 12, True,
         "54bb0481a39242ee8208d7dfdc6acc65085f1765e838b81974a7c9f5921bd578"),
        (17800, 12000, 4, 4, 544, 1730, 0, 0, 8, True,
         "17444c63a843c0b608bdfa3ad032b2f65dd49641f3223b7c58014abb44222e95"),
        (3200, 4700, 12, 11, 1744, 1483, 1, 2, 10, True,
         "dcab9b2a20accdd1f296a0f4552fafc95e047ad83fcfc50300896251d2b68e9a"),
        (16384, 12288, 2, 2, 2048, 2048, 3, 3, 12, True,
         "a07bf1348ce2ac4a0c2c2c9f029438fe798f1949f66dd31eeeef959afc2a0033"),
    )
    for index, case in enumerate(cases):
        x, y, w, h, dx, dy, hx, hy, depth, compound, expected = case
        seed = hashlib.shake_128(b"av1 reference plane" + bytes((index,))).digest(2 * 17 * 13)
        content = struct.pack("<221H", *(v & ((1 << depth) - 1) for v, in struct.iter_unpack("<H", seed)))
        result = request(command, "inter_prediction", content, 17, 13, *case[:-1])
        assert result["tag"] == "Some", result
        samples = binary(result["values"][0])
        assert len(samples) == 4 * w * h
        assert hashlib.sha256(samples).hexdigest() == expected, (index, case)
    assert request(command, "inter_prediction", b"", 0, 13, *cases[0][:-1]) == "None"
    assert request(command, "inter_prediction", content, 17, 13, 0, 0, 129, 1, 1024, 1024, 0, 0, 12, False) == "None"

    for args, expected in (
        ((16, 16, 0, -1, False), [-96, 1024]),
        ((17, 27, 9, -21, True), [12836, 1626]),
        ((257, 17, 127, 166, False), [9564, 68]),
        ((64, 129, 0, 0, False), None),
    ):
        wire = json.dumps({"function": "media.inter_scale", "args": args}).encode()
        result = json.loads(invoke(command, request=wire))
        assert result == ("None" if expected is None else variant("Some", variant("Grid", *expected)))

    first = struct.pack("<6i", 100, -328, 2200, 5700, 9800, 26000)
    second = {"bytes": struct.pack("<6i", 1500, -35, 30, -5000, 9899, 1000).hex()}
    for depth, blend, expected in (
        (8, "Single", (100, 0, 255, 255, 255, 255)),
        (10, variant("Average", second), (50, 0, 70, 22, 616, 844)),
        (12, variant("Distance", second, 8, 254, 1, 36), (91, 0, 448, 923, 2455, 4095)),
        (8, variant("Distance", second, 8, 0, 0, 0), (77, 0, 27, 0, 255, 255)),
        (10, variant("Distance", second, 3, 7, 2, 5), (66, 0, 44, 0, 617, 551)),
    ):
        result = request(command, "inter_pixels", first, depth, blend)
        assert result["tag"] == "Some", result
        assert struct.unpack("<6H", binary(result["values"][0])) == expected
    assert request(command, "inter_pixels", first, 10, variant("Average", "")) == "None"
    assert request(command, "inter_pixels", first, 9, "Single") == "None"


def cfl_tests(command):
    # A 4:2:0 block with luma cropped on its right and bottom edges.
    lw, lh = 7, 6
    luma = [17 * x + 21 * y for y in range(lh) for x in range(lw)]
    dc = [8 if i < 8 else 247 for i in range(16)]
    base = {"bytes": sample_bytes(dc).hex()}
    luma_q3 = []
    for y in range(4):
        for x in range(4):
            u, v = min(2 * x, lw - 2), min(2 * y, lh - 2)
            luma_q3.append(2 * sum(luma[(v + j) * lw + u + i] for i in range(2) for j in range(2)))
    mean = (sum(luma_q3) + 8) // 16
    for alpha in (-16, -1, 0, 1, 16):
        scaled = [alpha * (sample - mean) for sample in luma_q3]
        delta = [((abs(value) + 32) // 64) * (-1 if value < 0 else 1) for value in scaled]
        expected = sample_bytes(min(255, max(0, d + c)) for d, c in zip(delta, dc))
        result = request(command, "cfl_pixels", sample_bytes(luma), base, lw, lh, 4, 4, True, True, alpha, 8)
        assert result["tag"] == "Prediction" and result["values"][:2] == [4, 4]
        assert binary(result["values"][2]) == expected
    assert request(command, "cfl_pixels", sample_bytes(luma), base, lw, lh, 4, 4, True, True, 17, 8) == "Invalid"


def jxl_container(*contents, minor=0, brand=b"jxl "):
    return box(b"JXL ", b"\x0d\x0a\x87\x0a") + box(b"ftyp", brand + uint(minor) + brand) + b"".join(contents)


def jxl_parts(coded):
    return box(b"jxlp", uint(0) + coded[:1]), box(b"jxlp", uint((1 << 31) + 1) + coded[1:])


def jxl_tests(command):
    # Raw libjxl fixtures exercise compact aspect ratio, compact explicit width,
    # large-width selector and an image that uses the non-compact height field.
    for name, width, height in (("ratio", 32, 24), ("explicit-small", 24, 32),
                                ("long", 537, 7), ("odd", 19, 13)):
        coded = (fixtures / (name + ".jxl")).read_bytes()
        assert coded.startswith(b"\xff\x0a")
        size = len(coded)
        first, last = jxl_parts(coded)
        catchall = box(b"uuid", bytes(16) + b"metadata")
        endings = (coded, jxl_container(box(b"jxlc", coded, extended=True)),
                   jxl_container(first, catchall, last), jxl_container(first, last, minor=1))
        for data in endings:
            w, h, stream = ok(request(command, "jpeg_xl", data, size), "Coded")
            assert (w, h) == (width, height), (name, w, h)
            assert binary(stream) == coded
            assert request(command, "jpeg_xl", data, size - 1) == refused("OutputLimit")

    coded = (fixtures / "ratio.jxl").read_bytes()
    first, last = jxl_parts(coded)
    size = len(coded)
    assert request(command, "jpeg_xl", jxl_container(first), size) == refused("Malformed")
    assert request(command, "jpeg_xl", jxl_container(first, first, last), size) == refused("Malformed")
    assert request(command, "jpeg_xl", jxl_container(first, last, first), size) == refused("Malformed")
    assert request(command, "jpeg_xl", jxl_container(first, box(b"jxlc", coded)), size) == refused("Malformed")
    assert request(command, "jpeg_xl", jxl_container(last, first), size) == refused("Malformed")
    assert request(command, "jpeg_xl", jxl_container(last, first, minor=1), size) == refused("Unsupported")
    assert request(command, "jpeg_xl", jxl_container(first, last, minor=2), size) == refused("Unsupported")
    assert request(command, "jpeg_xl", jxl_container(first, last, brand=b"avif"), size) == refused("Malformed")
    assert request(command, "jpeg_xl", jxl_container(box(b"jxlc", coded))[:-1], size) == refused("Malformed")
    assert request(command, "jpeg_xl", coded[:2], size) == refused("Malformed")


def jxl_frame_tests(command):
    # VarDCT and Modular files encoded with libjxl. The multi-group VarDCT
    # fixture crosses two 256-pixel group boundaries. Alpha is unassociated.
    cases = (
        ("long.jxl", 537, 7, [8, 0], 0, 13, b"", False, 20, (48, 202, 620, 432, 445, 32)),
        ("jxl-modular-gray-16.jxl", 19, 17, [16, 0], 1, 13, b"", True, 16, (572,)),
        ("jxl-modular-rgba.jxl", 23, 19, [8, 0], 0, 13, bytes((0, 8, 0, 0, 0)), True, 12, (994,)),
        ("jxl-float-gray.jxl", 17, 9, [32, 8], 1, 8, b"", True, 16, (357,)),
    )
    for name, width, height, depth, space, transfer, extras, modular, start, sizes in cases:
        data = (fixtures / name).read_bytes()
        _, _, contents = ok(request(command, "jpeg_xl", data, len(data)), "Coded")
        raw = binary(contents)
        for wire in (data, raw, jxl_container(*jxl_parts(raw))):
            w, h, header = ok(request(command, "jpeg_xl_metadata", wire, len(raw)), "Image")
            assert (w, h) == (width, height)
            sample, _, xyb, profile, display, _, channels, _ = header["values"]
            assert sample == {"tag": "Sample", "values": depth}
            assert xyb == (not modular)
            assert profile["tag"] == "Enumerated"
            assert profile["values"][0] == space
            assert profile["values"][3] == {"tag": "Named", "values": [transfer]}
            assert display["values"] == [1, "Unspecified", "Unspecified", "Still"]
            assert binary(channels) == extras
            fw, fh, description, coding, filters, directory, payload = ok(
                request(command, "jpeg_xl_frame", wire, len(raw)), "Coded")
            assert (fw, fh, description) == (width, height, header)
            assert coding["tag"] == "Mode" and coding["values"][:4] == [modular, 0, int(modular), 1]
            assert filters["tag"] == "Loops"
            assert binary(payload) == raw
            assert directory["tag"] == "Groups"
            lengths, location, end = directory["values"]
            assert binary(lengths) == b"".join(size.to_bytes(4, "little") for size in sizes)
            assert (location, end) == (start, len(raw))
        at = start
        for index, size in enumerate(sizes):
            packet = request(command, "jpeg_xl_group", raw, len(raw), index, size)
            assert packet["tag"] == "Ok" and binary(packet["values"][0]) == raw[at:at + size]
            assert request(command, "jpeg_xl_group", raw, len(raw), index, size - 1) == refused("OutputLimit")
            at += size
        assert request(command, "jpeg_xl_group", raw, len(raw), len(sizes), len(raw)) == refused("Malformed")
        assert request(command, "jpeg_xl_metadata", raw, len(raw) - 1) == refused("OutputLimit")
        assert request(command, "jpeg_xl_frame", raw[:-1], len(raw)) == refused("Malformed")

    # A compact size header followed by intrinsic/preview sizes, animation
    # timing, tone mapping and one length-delimited metadata extension.
    fields = (
        (1, 1), (2, 5), (1, 3),
        (0, 1), (1, 1), (5, 3),
        (1, 1), (1, 1), (3, 5), (0, 3), (1, 5),
        (1, 1), (0, 1), (0, 2), (2, 6), (1, 3),
        (1, 1), (0, 2), (0, 2), (1, 2), (5, 3), (1, 1),
        (0, 1), (1, 2), (1, 1), (0, 2), (0, 1), (1, 1),
        (15360, 16), (32768, 16), (1, 1), (14336, 16),
        (1, 2), (0, 4), (1, 2), (2, 4), (5, 3),
    )
    encoded, length = 0, 0
    for value, width in fields:
        encoded |= value << length
        length += width
    raw = b"\xff\x0a" + encoded.to_bytes((length + 7) // 8, "little")
    w, h, header = ok(request(command, "jpeg_xl_metadata", raw, len(raw)), "Image")
    assert (w, h) == (24, 24)
    assert header["values"][0] == {"tag": "Sample", "values": [10, 0]}
    assert header["values"][4]["values"] == [6, {"tag": "Size", "values": [16, 32]},
                                               {"tag": "Size", "values": [3, 3]},
                                               {"tag": "Timed", "values": [100, 1, 5, True]}]
    assert header["values"][5] == {"tag": "Levels", "values": [15360, 0, True, 14336]}
    assert header["values"][-1] == 16 + length
    assert request(command, "jpeg_xl_metadata", raw[:-1], len(raw)) == refused("Malformed")
    assert request(command, "jpeg_xl_frame", raw, len(raw)) == refused("Unsupported")


def jxl_pixel_tests(command):
    # libjxl encodes the grayscale/alpha images and the predictor trees. The
    # hashes cover interleaved native-depth samples independently read by libjxl.
    cases = (
        ("jxl-modular-constant.jxl", 4, 3, 1, 8, "4fbfdae7450398054538a8abb6b947b73341de1294bff8e15c263049158809fd"),
        ("jxl-gray-ramp.jxl", 11, 9, 1, 8, "7d961d9ccb5e987e37b66ebdd70208dd42e9ec1b1d79c096c8083338a5c90c66"),
        ("jxl-gray-flat16.jxl", 7, 5, 1, 16, "fad7896a4e0127f9d62e983422fbbd6533dba0adbd2e491adc99a715996a0a46"),
        ("jxl-gray-ramp16.jxl", 7, 6, 1, 16, "9dc5f72515d648136d43c049dd384a3165b1633417cd01f7f3be7801b5eb9e5c"),
        ("jxl-gray-west.jxl", 8, 7, 1, 8, "b704f7852e7a41fa2935342c772154359edcf9a69b99be7c2c34b40cd89b1108"),
        ("jxl-rgba-flat.jxl", 5, 4, 4, 8, "9b0305f81bd6c17460c997fc0a3dc6b004e70fbbb23fa87b79bcb0b78fdb32c9"),
        ("jxl-tree-bands.jxl", 13, 9, 3, 8, "84befd310b84ef912a3bc7c35fd5f4b4441e1e0c9e82e2203f8040dee4eb1077"),
        ("jxl-tree-weighted.jxl", 11, 8, 3, 8, "f7182cd47bfced6aaef4cb24f93a9684bbc6f71fbc7478f5e105f0291c28616c"),
        ("jxl-tree-channel.jxl", 9, 5, 3, 8, "6c117d840581d6c9dd321f258fa89f4bbc9c7b03dd2288b2968309dacfc5a621"),
        ("jxl-tree-vertical.jxl", 7, 9, 3, 8, "7bacb7e898c9e0218cf26ede3724571ef3a0e3d28c01762ca12cea10949cd3d1"),
        ("jxl-gray-wire.jxl", 13, 8, 1, 8, "33bf7fb6483b686827e395a62fc9fefbaf7aaa6e914041ca0330c0c287d9ae9e"),
        ("jxl-gray-checker.jxl", 13, 9, 1, 8, "1806535e0af6257de7a9acc2be61ef082725654ff2b14139b8457815e0a14108"),
        ("jxl-rgb-ycocg.jxl", 8, 6, 3, 8, "926e6efaf770d58ca1b378706f8139c06becc1ad5512b6fd63ee860581835ca3"),
        ("jxl-rgb-ycocg-edge.jxl", 9, 6, 3, 8, "64bc1a986618d63e481d47e40136a2aa8ad3237c917ae1749bc54a992b8160b6"),
        ("jxl-rgb-permute.jxl", 8, 6, 3, 8, "8a19fa462395a1c1c65a199f8b32a5315e6f075a435ad244cefcf06af445ad4c"),
        ("jxl-rgb-flat.jxl", 7, 6, 3, 8, "2c700dc1b731703d16de7fce865d663bfa7889ac7818b5dce294c51c56c4b02b"),
        ("jxl-rgba-ramp.jxl", 7, 5, 4, 8, "ac9b45c43a7e93a0820f6f77ff1e6d704c582888dda097f7dec67d5249298598"),
        ("jxl-ans-tree-16.jxl", 16, 5, 3, 8, "762a5b4f37fe4297da1f2c9dabf343146f6bd8db5a489a0f285117dc78478d77"),
        ("jxl-ans-tree-48.jxl", 48, 5, 3, 8, "07c6227c1a94619ef367067b938133462fb0fb6a2c0172c5b32065646c00019f"),
        ("jxl-ans-tree-96.jxl", 96, 5, 3, 8, "a2957f8274b67c59c4fee6f29ac1638979d264bc574545b6a2b1fe0fffbadff9"),
        ("jxl-coded-map.jxl", 16, 5, 3, 8, "762a5b4f37fe4297da1f2c9dabf343146f6bd8db5a489a0f285117dc78478d77"),
        ("jxl-coded-map-mtf.jxl", 16, 5, 3, 8, "762a5b4f37fe4297da1f2c9dabf343146f6bd8db5a489a0f285117dc78478d77"),
        ("jxl-lz-clipped-runs.jxl", 61, 37, 1, 8, "41cc1313aab5084d4c5d4b3994026411892ed7b0a8568137bc042125c43e447a"),
        # Huffman in alternating bars, ANS in the other LZ77 rasters.
        ("jxl-lz-alternating-bars.jxl", 97, 10, 1, 8, "8e37ef815aa8c0e6fe81ea232657c494fb5ef03c6e032e395bc15ef672aadc68"),
        ("jxl-lz-alternating-gradient.jxl", 64, 64, 1, 8, "337169e30cf0f0f28ab9c7db7e03c4ff82237bddaea2aa845c8cb0e4fd7be956"),
        ("jxl-lz-noisy-repeats.jxl", 93, 57, 1, 8, "e6a8472271297916d3acc729e4359b95a239435cf7e1ecc073b744765ee12cd7"),
        ("jxl-lz-color-tiles.jxl", 77, 29, 3, 8, "57506f82081eb02e2464a9fb14e68e94cfa37c4fc47b674c48bc15222e503187"),
        ("jxl-lz-color-runs.jxl", 29, 23, 3, 8, "9cc42a72b0486167d5c683b262817873678915ec68adeb81164695bbe27eec9f"),
        ("jxl-lz-random-repeat.jxl", 117, 127, 1, 8, "3977ddfea016aa1d3f5b754133086fe058a5f24ddd68c4f03df07e5d85e9b9cf"),
        # Nested coded maps start with an empty history. The second match extends past the map.
        ("jxl-lz-context.jxl", 4, 3, 1, 8, "4fbfdae7450398054538a8abb6b947b73341de1294bff8e15c263049158809fd"),
        ("jxl-lz-context-trailing.jxl", 4, 3, 1, 8, "4fbfdae7450398054538a8abb6b947b73341de1294bff8e15c263049158809fd"),
        # libjxl 0.13 decodes the palette and wide-row fixtures.
        # The wide weighted palette crosses a row block carrying the two preceding errors.
        # The largest table has 70,911 colors and 66,816 deltas.
        ("jxl-palette-mono-local.jxl", 73, 29, 1, 8, "38df6c2ac926aa3a1a845054d136b49245cf4d00daaa75e8b834d0b5c014a155"),
        ("jxl-palette-rgb.jxl", 37, 29, 3, 8, "343e97dfec4ec22cd0efc6a0ec5613cf0f1606fee8d82b3739a48f8704cc2b77"),
        ("jxl-palette-rgba.jxl", 61, 67, 4, 8, "3dbdb66a746b5e905c0918552d89dd4bfe45bbe3cabe8d755e9c6c854681d431"),
        ("jxl-palette-rgb-rct-local.jxl", 61, 67, 3, 8, "c8a0d7a13c0f2935c668bea559b56de5a07c8c3f879d4217207de521a3df2c14"),
        ("jxl-palette-rgb-native16.jxl", 39, 31, 3, 16, "adad300e3e14047d8352b1a27a047a61d23447ed648dbcbbf04014c818d7fcca"),
        ("jxl-palette-rgb-deltas-flat.jxl", 45, 67, 3, 8, "cd6adeeb30a027d781ee54d32ec4b15f780e684fcfc53df83d1c532b16fccb15"),
        ("jxl-palette-rgb-deltas-weighted.jxl", 45, 67, 3, 8, "7050fcacf3fbc6622aaae3163c7349deb4f84f3a00aa124bbd6ed59b8ce8af76"),
        ("jxl-palette-rgb-deltas-wide-weighted.jxl", 353, 21, 3, 8, "1661144f5ef0e586ea82db3d2dc9e31cec53a7dce9d8e63852c9230ef6303f9c"),
        ("jxl-palette-mono-empty.jxl", 4, 3, 1, 8, "9d908ecfb6b256def8b49a7c504e6c889c4b0e41fe6ce3e01863dd7b61a20aa0"),
        ("jxl-palette-mono-maximum-table.jxl", 4, 3, 1, 8, "9d908ecfb6b256def8b49a7c504e6c889c4b0e41fe6ce3e01863dd7b61a20aa0"),
        ("jxl-modular-wide-tree.jxl", 353, 19, 3, 8, "f2afc40d4a2c3343652630ec0c7354dbfc8cc70842b758a7ad608e021f5b4bd0"),
        # Libjxl verifies the default and explicit Squeeze schedules.
        # The mono palette fixture also squeezes its metadata plane.
        ("jxl-squeeze-gray-one-wide.jxl", 1, 35, 1, 8, "0ea242fafe946a04f948fa3d95b3ff2ed0604fc14b15ad3f750c28c8a1f11ea3"),
        ("jxl-squeeze-wide-gray.jxl", 33, 13, 1, 8, "7407db0a4f7490e6bd36f7aab3bfd0855019c6fbd75aeb84448bd33b7903149b"),
        ("jxl-squeeze-tall-gray.jxl", 11, 35, 1, 8, "562c8b5b0f00f69da390d8930733ef2892dcc51610f63758c74767ddd2602b17"),
        ("jxl-squeeze-rgb-narrow.jxl", 3, 27, 3, 8, "ad0ba976dedbfb4318ce8dfd54a309e1a17c77577756461cc7d57c197cd42fe5"),
        ("jxl-squeeze-rgb-odd.jxl", 23, 25, 3, 8, "918da9ff780e1318b38c5c7efd189be9de713d198c8d064e0567013ef56555b2"),
        ("jxl-squeeze-rgb-rct.jxl", 47, 43, 3, 8, "309b676c2f190bd55b4a492ca149e0bb9135730a9dce8ed6e867bfa0fa59d572"),
        ("jxl-squeeze-rgb-square.jxl", 13, 13, 3, 8, "69eda40539cfaf24402a9b44ae1dcadcb98768048a04f09c50d62f3aec8024c3"),
        ("jxl-squeeze-wide-gray-explicit.jxl", 33, 13, 1, 8, "7407db0a4f7490e6bd36f7aab3bfd0855019c6fbd75aeb84448bd33b7903149b"),
        ("jxl-squeeze-rgb-square-explicit.jxl", 13, 13, 3, 8, "69eda40539cfaf24402a9b44ae1dcadcb98768048a04f09c50d62f3aec8024c3"),
        ("jxl-squeeze-mono-palette-meta.jxl", 4, 3, 1, 8, "9d908ecfb6b256def8b49a7c504e6c889c4b0e41fe6ce3e01863dd7b61a20aa0"),
        ("jxl-squeeze-rgb-palette.jxl", 43, 19, 3, 8, "3209cd49e1dd270064bb3e523e810ce286b88b754e4401d7d9d8a0c0c0d7b0a4"),
        ("jxl-squeeze-rgb-palette-shifts.jxl", 61, 55, 3, 8, "7db220d5c52ca1057a4248b2b1e096d5302ac2132f16229a5d76e1cd60c2b858"),
        ("jxl-squeeze-rgb-native16.jxl", 29, 17, 3, 16, "3491ffe6bee8aef3e27cfbd94e596d8fbd84cacd4b6032eff80dc4bd922bf36a"),
    )
    for name, width, height, channels, depth, digest in cases:
        data = (fixtures / name).read_bytes()
        _, _, payload = ok(request(command, "jpeg_xl", data, len(data)), "Coded")
        raw = binary(payload)
        for source in (data, raw, jxl_container(*jxl_parts(raw))):
            w, h, nc, bits, samples = ok(request(command, "jpeg_xl_decode", source, len(raw), width * height), "Raster")
            assert (w, h, nc, bits) == (width, height, channels, depth)
            packed = binary(samples)
            assert len(packed) == 2 * width * height * channels
            assert hashlib.sha256(packed).hexdigest() == digest, name
        assert request(command, "jpeg_xl_decode", raw, len(raw), width * height - 1) == refused("OutputLimit")
        assert request(command, "jpeg_xl_decode", raw, len(raw) - 1, width * height) == refused("OutputLimit")
        assert request(command, "jpeg_xl_decode", raw[:-1], len(raw), width * height) == refused("Malformed")

    # The last three bits in this group's final byte are zero padding.
    raw = (fixtures / "jxl-modular-constant.jxl").read_bytes()
    assert request(command, "jpeg_xl_decode", raw[:-1] + bytes((raw[-1] | 128,)), len(raw), 12) == refused("Malformed")
    # This changes the ANS seed while leaving a complete sequence of
    # residuals and zero padding. The terminal state must match 0x130000.
    raw = bytearray((fixtures / "jxl-gray-checker.jxl").read_bytes())
    raw[32] ^= 32
    assert request(command, "jpeg_xl_decode", bytes(raw), len(raw), 13 * 9) == refused("Malformed")
    gap = (fixtures / "jxl-coded-map-gap.jxl").read_bytes()
    assert request(command, "jpeg_xl_decode", gap, len(gap), 16 * 5) == refused("Malformed")
    # Select a channel outside the grayscale layout in an explicit Squeeze step.
    raw = bytearray((fixtures / "jxl-squeeze-wide-gray-explicit.jxl").read_bytes())
    raw[17] |= 28
    assert request(command, "jpeg_xl_decode", bytes(raw), len(raw), 33 * 13) == refused("Malformed")
    # The frame-inspection fixture also uses features outside the pixel profile.
    vardct = (fixtures / "odd.jxl").read_bytes()
    assert request(command, "jpeg_xl_decode", vardct, len(vardct), 19 * 13) == refused("Unsupported")


def jxl_multigroup_tests(command):
    # Libjxl decodes each frame, including global or tile-local palettes,
    # Squeeze across odd tile edges, alpha, and 16-bit samples.
    cases = (
        ("jxl-groups-gray-right-edge.jxl", 173, 11, 1, 8, "48e0021caa74fa24ad002cb2bfdc184bfc5e9507396ed6c929d9264341f5de7a"),
        ("jxl-groups-gray-bottom-edge.jxl", 19, 171, 1, 8, "d0222e4a81e9d5fbd3dfa62aa77e441796a183eb1d7e116c6302e05a695ed775"),
        ("jxl-groups-rgb-four-tiles-rct.jxl", 173, 147, 3, 8, "40fe2c8df412ac8e6890a102577b8cd3fdb6856f80a7976c190b04edeaba4d42"),
        ("jxl-groups-rgba-four-tiles.jxl", 149, 141, 4, 8, "2f814acf0d817f89d83170ca98e24e479104bca6331c87f083e833b908c59c22"),
        ("jxl-groups-rgb-palette-four-tiles.jxl", 143, 133, 3, 8, "6078e676a3e1a82fa05b686fde62ec48fa43107ba3a0d2c853bfdb30d5ad80fb"),
        ("jxl-groups-rgb-squeeze-four-tiles.jxl", 185, 137, 3, 8, "921fa5549d0dd029ad52a0952465ad67da60d4fb1c60d21cd9b9c1347166df5d"),
        ("jxl-groups-gray-squeeze-two-tiles.jxl", 289, 25, 1, 8, "6d3549f7f61bab17f0f14628fbd3e40d25f5a1065e9583616fea87df4869aa78"),
        ("jxl-groups-rgb-squeeze-shifted-edge.jxl", 519, 263, 3, 8, "03f8ac2ee357af6f5dc861b6a37b38ffbc8db6639ca547630d5ad2e797de91c2"),
        ("jxl-groups-gray-local-palettes.jxl", 179, 149, 1, 8, "e58d531f407d4c8f6381c8d461581f434e68b1a2e68d335462c0cdfb37a3697a"),
        ("jxl-groups-rgb-local-palettes.jxl", 161, 143, 3, 8, "f4c63ecc00720f58819cf651a14f030052da385a283290972187c463881d6cdf"),
        ("jxl-groups-rgb-native16.jxl", 131, 23, 3, 16, "804aa85c00ee2f1bc83f203187147f58c1745f159dba68828fe993498d8410d1"),
    )
    for name, width, height, channels, depth, digest in cases:
        data = (fixtures / name).read_bytes()
        result = ok(request(command, "jpeg_xl_decode", data, len(data), width * height), "Raster")
        assert result[:4] == [width, height, channels, depth], name
        samples = binary(result[4])
        assert len(samples) == 2 * width * height * channels, name
        assert hashlib.sha256(samples).hexdigest() == digest, name

    # This LF global stream has a shared ANS model and no pixel symbols.
    # The encoder still emits the 32-bit signature starting at bit 315.
    data = (fixtures / "jxl-groups-gray-right-edge.jxl").read_bytes()
    frame = ok(request(command, "jpeg_xl_frame", data, len(data)), "Coded")
    _, start, _ = frame[5]["values"]
    raw = binary(frame[6])
    wrapped = jxl_container(*jxl_parts(raw))
    result = ok(request(command, "jpeg_xl_decode", wrapped, len(raw), 173 * 11), "Raster")
    assert hashlib.sha256(binary(result[4])).hexdigest() == cases[0][-1]
    assert request(command, "jpeg_xl_decode", raw[:-1], len(raw), 173 * 11) == refused("Malformed")
    assert request(command, "jpeg_xl_decode", raw, len(raw), 173 * 11 - 1) == refused("OutputLimit")
    broken = bytearray(raw)
    broken[start + 39] ^= 8
    assert request(command, "jpeg_xl_decode", bytes(broken), len(raw), 173 * 11) == refused("Malformed")


def jxl_scheduled_tests(command):
    # Libjxl supplies byte-identical samples with scanline and center-first
    # group storage. The two-pass frames split the Squeeze bands by shift.
    cases = (
        ("jxl-reordered-rgb-four-tiles-rct.jxl", 173, 147, 3, 8, 1, True, "40fe2c8df412ac8e6890a102577b8cd3fdb6856f80a7976c190b04edeaba4d42"),
        ("jxl-reordered-gray-local-palettes.jxl", 179, 149, 1, 8, 1, True, "e58d531f407d4c8f6381c8d461581f434e68b1a2e68d335462c0cdfb37a3697a"),
        ("jxl-reordered-rgb-native16.jxl", 131, 23, 3, 16, 1, True, "804aa85c00ee2f1bc83f203187147f58c1745f159dba68828fe993498d8410d1"),
        ("jxl-reordered-rgb-squeeze-shifted-edge.jxl", 519, 263, 3, 8, 1, True, "03f8ac2ee357af6f5dc861b6a37b38ffbc8db6639ca547630d5ad2e797de91c2"),
        ("jxl-progressive-rgb-four-tiles.jxl", 185, 137, 3, 8, 2, False, "921fa5549d0dd029ad52a0952465ad67da60d4fb1c60d21cd9b9c1347166df5d"),
        ("jxl-progressive-rgb-shifted-edge.jxl", 519, 263, 3, 8, 2, False, "03f8ac2ee357af6f5dc861b6a37b38ffbc8db6639ca547630d5ad2e797de91c2"),
        ("jxl-progressive-mono-empty-passes.jxl", 289, 25, 1, 8, 2, False, "6d3549f7f61bab17f0f14628fbd3e40d25f5a1065e9583616fea87df4869aa78"),
        ("jxl-progressive-reordered-rgb.jxl", 185, 137, 3, 8, 2, True, "921fa5549d0dd029ad52a0952465ad67da60d4fb1c60d21cd9b9c1347166df5d"),
        ("jxl-progressive-gray-single-tile.jxl", 33, 13, 1, 8, 2, False, "7407db0a4f7490e6bd36f7aab3bfd0855019c6fbd75aeb84448bd33b7903149b"),
    )
    for name, w, h, channels, depth, passes, reordered, digest in cases:
        data = (fixtures / name).read_bytes()
        frame = ok(request(command, "jpeg_xl_frame", data, len(data)), "Coded")
        assert frame[:2] == [w, h] and frame[3]["values"][5] == passes, name
        assert frame[5]["tag"] == ("Reordered" if reordered else "Groups"), name
        result = ok(request(command, "jpeg_xl_decode", data, len(data), w * h), "Raster")
        assert result[:4] == [w, h, channels, depth], name
        samples = binary(result[4])
        assert len(samples) == 2 * w * h * channels and hashlib.sha256(samples).hexdigest() == digest, name

    def section(data, index):
        decoded = request(command, "jpeg_xl_group", data, len(data), index, len(data))
        assert decoded["tag"] == "Ok", (index, decoded)
        return binary(decoded["values"][0])

    for permuted, canonical, count in (
        ("jxl-reordered-rgb-four-tiles-rct.jxl", "jxl-groups-rgb-four-tiles-rct.jxl", 7),
        ("jxl-progressive-reordered-rgb.jxl", "jxl-progressive-rgb-four-tiles.jxl", 11),
    ):
        permuted_data = (fixtures / permuted).read_bytes()
        canonical_data = (fixtures / canonical).read_bytes()
        frame = ok(request(command, "jpeg_xl_frame", permuted_data, len(permuted_data)), "Coded")
        order = binary(frame[5]["values"][0])
        assert len(order) == 4 * count
        assert order != b"".join(i.to_bytes(4, "little") for i in range(count))
        for index in range(count):
            assert section(permuted_data, index) == section(canonical_data, index), (permuted, index)
        raw = binary(frame[6])
        assert request(command, "jpeg_xl_group", raw, len(raw), count, len(raw)) == refused("Malformed")
        assert request(command, "jpeg_xl_frame", raw[:-1], len(raw)) == refused("Malformed")
        assert request(command, "jpeg_xl_frame", raw + b"\x00", len(raw) + 1) == refused("Malformed")


def jxl_vardct_tests(command):
    # Generated by cjxl and decoded by djxl 0.13. Reference 8-bit samples
    # include libjxl's rounding and dithering.
    cases = (
        ("gray-flat", 1, 1, 1),
        ("gray-detail", 8, 8, 1),
        ("mixed-transforms", 89, 97, 3),
        ("rectangular-transforms", 73, 59, 3),
        ("gaborish", 64, 60, 3),
        ("cross-grid", 267, 259, 1),
        ("reordered", 270, 84, 3),
        # The AFV fixtures exercise all four orientations and nonsymmetric 4x4 neighbors.
        ("afv-corners", 40, 40, 1),
        ("afv-asymmetric", 40, 40, 1),
        ("afv-color", 40, 40, 3),
        ("two-coefficient-orders", 112, 96, 1),
        # Custom scan families 2, 4, and 6, with natural-order blocks mixed in.
        ("order-dct16", 128, 128, 1),
        ("order-dct8x16", 128, 128, 1),
        ("order-dct16x8", 128, 128, 1),
        ("order-dct16x32", 128, 128, 1),
        ("order-dct32x16", 128, 128, 1),
    )
    for name, width, height, channels in cases:
        base = fixtures / ("jxl-vardct-" + name)
        data = base.with_suffix(".jxl").read_bytes()
        area = width * height
        frame = ok(request(command, "jpeg_xl_frame", data, len(data)), "Coded")
        assert frame[:2] == [width, height] and frame[3]["values"][0] is False, name
        if name in ("reordered", "cross-grid"):
            assert frame[5]["tag"] == "Reordered"
        raster = ok(request(command, "jpeg_xl_decode", data, len(data), area), "Raster")
        assert raster[:4] == [width, height, channels, 8], name
        actual = binary(raster[4])
        expected = zlib.decompress(base.with_suffix(".samples.zlib").read_bytes())
        assert len(actual) == 2 * area * channels and len(expected) == area * channels, name
        assert actual[1::2] == bytes(area * channels), name
        assert all(abs(a - b) <= 1 for a, b in zip(actual[::2], expected)), name
        assert request(command, "jpeg_xl_decode", data, len(data), area - 1) == refused("OutputLimit"), name
        raw = binary(frame[6])
        assert request(command, "jpeg_xl_decode", raw[:-1], len(raw), area) == refused("Malformed"), name


def jxl_vardct_progressive_tests(command):
    # libjxl writes separate AC passes for spectral progression and for
    # refinement of shifted coefficients. Each pass can use a different scan.
    cases = (
        ("small-spectral", 64, 60, 3, 3),
        ("small-refined", 64, 60, 3, 2),
        ("rgb-spectral", 270, 84, 3, 3),
        ("rgb-refined", 270, 84, 3, 2),
        ("reordered-spectral", 267, 259, 1, 3),
        ("dct16-spectral", 128, 128, 1, 3),
        ("dct16x32-refined", 128, 128, 1, 2),
        # The final eight passes carry no coefficients.
        ("eleven-passes", 48, 84, 3, 11),
    )
    for name, w, h, channels, passes in cases:
        base = fixtures / ("jxl-vardct-prog-" + name)
        data = base.with_suffix(".jxl").read_bytes()
        frame = ok(request(command, "jpeg_xl_frame", data, len(data)), "Coded")
        assert frame[:2] == [w, h], name
        assert frame[3]["values"][0] is False and frame[3]["values"][5] == passes, name
        if name == "reordered-spectral":
            assert frame[5]["tag"] == "Reordered", name
        raster = ok(request(command, "jpeg_xl_decode", data, len(data), w * h), "Raster")
        assert raster[:4] == [w, h, channels, 8], name
        actual = binary(raster[4])
        expected = zlib.decompress(base.with_suffix(".samples.zlib").read_bytes())
        assert len(expected) == w * h * channels and len(actual) == 2 * len(expected), name
        assert actual[1::2] == bytes(len(expected)), name
        assert all(abs(a - b) <= 1 for a, b in zip(actual[::2], expected)), name
        assert request(command, "jpeg_xl_decode", data, len(data), w * h - 1) == refused("OutputLimit"), name

    # The directory describes the shortened packet correctly. The error
    # must be caught while decoding an AC pass.
    short = (fixtures / "jxl-vardct-prog-truncated-packet.jxl").read_bytes()
    ok(request(command, "jpeg_xl_frame", short, len(short)), "Coded")
    assert request(command, "jpeg_xl_decode", short, len(short), 48 * 84) == refused("Malformed")

def jxl_vardct_precision_tests(command):
    # The 16-bit two-pass file exercises precision after AC refinement.
    # The DC fixtures alter the global settings of a libjxl codestream.
    cases = (
        ("gray-10", 37, 29, 1, 10),
        ("rgb-12", 53, 39, 3, 12),
        ("rgb-16", 64, 48, 3, 16),
        ("gray-16", 64, 48, 1, 16),
        ("rgb-16-refined", 64, 48, 3, 16),
        ("dc-weights", 270, 84, 3, 8),
        ("dc-correlation", 270, 84, 3, 8),
        ("dc-weights-and-correlation", 270, 84, 3, 8),
    )
    for name, w, h, channels, depth in cases:
        base = fixtures / ("jxl-vardct-precision-" + name)
        data = base.with_suffix(".jxl").read_bytes()
        raster = ok(request(command, "jpeg_xl_decode", data, len(data), w * h), "Raster")
        assert raster[:4] == [w, h, channels, depth], name
        count = w * h * channels
        expected = struct.unpack(f"<{count}H", zlib.decompress(base.with_suffix(".samples.zlib").read_bytes()))
        actual = struct.unpack(f"<{count}H", binary(raster[4]))
        assert all(a < 1 << depth and abs(a - b) <= 1 for a, b in zip(actual, expected)), name
        assert request(command, "jpeg_xl_decode", data, len(data), w * h - 1) == refused("OutputLimit"), name


def jxl_epf_tests(command):
    # Exercise all three EPF strengths, the cropped image edge, and a reordered
    # four-group image whose filtered pixels differ across iteration settings.
    cases = (
        ("epf-one", 64, 64, 3, 1),
        ("epf-two", 64, 64, 3, 2),
        ("epf-three", 64, 64, 3, 3),
        ("epf-cropped", 64, 60, 3, 3),
        ("epf-cross-grid", 267, 259, 1, 2),
    )
    for name, w, h, channels, iterations in cases:
        base = fixtures / ("jxl-vardct-" + name)
        data = base.with_suffix(".jxl").read_bytes()
        frame = ok(request(command, "jpeg_xl_frame", data, len(data)), "Coded")
        assert frame[:2] == [w, h], name
        assert frame[4]["tag"] == "Loops" and frame[4]["values"][1] == iterations, name
        if name == "epf-cross-grid":
            assert frame[5]["tag"] == "Reordered", name
        raster = ok(request(command, "jpeg_xl_decode", data, len(data), w * h), "Raster")
        assert raster[:4] == [w, h, channels, 8], name
        expected = zlib.decompress(base.with_suffix(".samples.zlib").read_bytes())
        actual = binary(raster[4])
        assert len(expected) == w * h * channels and len(actual) == 2 * len(expected), name
        assert actual[1::2] == bytes(len(expected)), name
        assert all(abs(a - b) <= 1 for a, b in zip(actual[::2], expected)), name


def visual_entry(codec=b"avc1", reference=1):
    base = bytes(6) + uint(reference, size=2) + bytes(16) + uint(32, 24, size=2) + bytes(50)
    config_tag = {b"avc1": b"avcC", b"avc3": b"avcC", b"hvc1": b"hvcC", b"hev1": b"hvcC",
                  b"av01": b"av1C", b"vp08": b"vpcC", b"vp09": b"vpcC"}[codec]
    return box(codec, base + box(config_tag, b"\x01test"))


def mp4_movie(tables, extensions=b""):
    handle = full(b"hdlr", 0, bytes(4) + b"vide" + bytes(12) + b"\0")
    local_url = full(b"url ", 1, b"")
    external_url = full(b"url ", 0, b"remote\0")
    data_info = box(b"dinf", full(b"dref", 0, uint(2) + local_url + external_url))
    media_info = box(b"minf", data_info + box(b"stbl", tables))
    clock = full(b"mdhd", 1 << 24, bytes(16) + uint(1000) + bytes(12))
    track = full(b"tkhd", 1 << 24, bytes(16) + uint(7) + bytes(60))
    return box(b"moov", extensions + box(b"trak", track + box(b"mdia", clock + handle + media_info)))


def fixed_mp4(offset=16, reference=1, codec=b"avc1", extensions=b""):
    description = full(b"stsd", 0, uint(1) + visual_entry(codec, reference))
    locations = full(b"co64", 0, uint(1) + uint(offset, size=8))
    sizes = full(b"stsz", 0, uint(2, 3))
    mapping = full(b"stsc", 0, uint(1, 1, 3, 1))
    decode_time = full(b"stts", 0, uint(2, 1, 5, 2, 10))
    composition_time = full(b"ctts", 1 << 24, uint(2, 1, 0, 2, 4294967294))
    movie = mp4_movie(description + locations + sizes + mapping + decode_time + composition_time, extensions)
    return box(b"mdat", b"abcdef", extended=True) + movie


def mp4_tests(command):
    fixture = (fixtures / "avc-aac.mp4").read_bytes()
    # FFprobe -ignore_editlist 1, using the video stream only, in decode order.
    packets = [
        (1819, 1359, 2048, True),
        (3783, 71, 5120, False),
        (3854, 13, 3072, False),
        (4044, 13, 4096, False),
        (4729, 34, 7168, False),
        (4763, 13, 6144, False),
        (5105, 732, 8192, True),
        (6258, 52, 11264, False),
        (6310, 19, 9216, False),
        (6750, 13, 10240, False),
        (7184, 38, 13312, False),
        (7222, 13, 12288, False),
        (7656, 679, 14336, True),
        (8739, 14, 15360, False),
    ]
    details = ok(request(command, "track", fixture, 0), "Video")
    assert details[:6] == [1, "avc1", 52, 34, 12288, len(packets)], details
    config = "0164000affe100196764000aacd9447e788c0440000003004000000603c489658001000668ebe3cb22c0fdf8f800"
    assert binary(details[6]) == bytes.fromhex(config)
    for index, (offset, size, pts, key) in enumerate(packets):
        sample = ok(request(command, "sample", fixture, 0, index, size), "Coded")
        assert sample[:4] == [1024 * index, pts, 1024, key], (index, sample[:4])
        assert binary(sample[4]) == fixture[offset:offset + size], index
    assert request(command, "sample", fixture, 0, 0, packets[0][1] - 1) == refused("OutputLimit")
    assert request(command, "sample", fixture, 0, len(packets), 2000) == refused("OutOfRange")
    assert request(command, "sample", fixture, 0, -1, 2000) == refused("OutOfRange")
    assert request(command, "track", fixture, 1) == refused("OutOfRange")  # The other track is audio.
    assert request(command, "sample", fixture[:-1], 0, 0, 2000) == refused("Malformed")

    fixed = fixed_mp4()
    details = ok(request(command, "track", fixed, 0), "Video")
    assert details[:6] == [7, "avc1", 32, 24, 1000, 3], details
    for index, expected in enumerate(([0, 0, 5, True, "ab"], [5, 3, 10, True, "cd"], [15, 13, 10, True, "ef"])):
        sample = ok(request(command, "sample", fixed, 0, index, 2), "Coded")
        assert sample == expected, sample
    assert request(command, "sample", fixed_mp4(offset=8), 0, 0, 2) == refused("Malformed")
    assert request(command, "sample", fixed_mp4(offset=14), 0, 1, 2) == refused("Malformed")
    assert request(command, "sample", fixed_mp4(offset=21), 0, 0, 2) == refused("Malformed")
    assert request(command, "sample", fixed_mp4(reference=2), 0, 0, 2) == refused("Unsupported")
    for codec in (b"avc3", b"hvc1", b"hev1", b"av01", b"vp08", b"vp09"):
        video = fixed_mp4(codec=codec)
        track = ok(request(command, "track", video, 0), "Video")
        assert track[1] == codec.decode() and binary(track[6]) == b"\x01test"
        assert ok(request(command, "sample", video, 0, 2, 2), "Coded") == [15, 13, 10, True, "ef"]


def fragment_mp4_tests(command):
    # FFmpeg remuxes of avc-aac.mp4 with audio before video. The four mux modes
    # use moof-relative, inherited, absolute and hybrid classic/fragment tables.
    positions = {
        "relative": (2975, 4334, 4405, 4418, 4960, 4994, 6490, 7222, 7274, 7293, 7927, 7965, 9260, 9939),
        "implicit": (2983, 4342, 4413, 4426, 4968, 5002, 6498, 7230, 7282, 7301, 7935, 7973, 9268, 9947),
        "absolute": (2999, 4358, 4429, 4442, 5000, 5034, 6546, 7278, 7330, 7349, 7999, 8037, 9348, 10027),
        "hybrid": (1519, 3483, 3731, 3744, 4974, 5008, 6520, 7252, 7304, 7323, 7973, 8011, 9322, 10001),
    }
    # These sizes and presentation timestamps come from FFprobe -ignore_editlist 1.
    sizes = (1359, 71, 13, 13, 34, 13, 732, 52, 19, 13, 38, 13, 679, 14)
    timestamps = (2048, 5120, 3072, 4096, 7168, 6144, 8192, 11264, 9216, 10240, 13312, 12288, 14336, 15360)
    for name, offsets in positions.items():
        data = (fixtures / f"fragment-{name}.mp4").read_bytes()
        track = ok(request(command, "track", data, 0), "Video")
        assert track[:6] == [2, "avc1", 52, 34, 12288, len(sizes)], (name, track[:6])
        for index, (offset, size, pts) in enumerate(zip(offsets, sizes, timestamps, strict=True)):
            sample = ok(request(command, "sample", data, 0, index, size), "Coded")
            assert sample[:4] == [1024 * index, pts, 1024, index in (0, 6, 12)], (name, index, sample[:4])
            assert binary(sample[4]) == data[offset:offset + size], (name, index)


def moof(sequence, track_header, *track_boxes):
    return box(b"moof", full(b"mfhd", 0, uint(sequence)) + box(b"traf", track_header + b"".join(track_boxes)))


def fragment_field_tests(command):
    extensions = box(b"mvex", full(b"trex", 0, uint(7, 1, 5, 2, 0x10000)))
    description = full(b"stsd", 0, uint(1) + visual_entry())
    init = mp4_movie(description + full(b"stsz", 0, uint(0, 0)), extensions)
    header = full(b"tfhd", 0x20000, uint(7))
    start = (1 << 32) + 20
    clock = full(b"tfdt", 1 << 24, uint(start, size=8))
    # First run inherits sizes and durations from trex and overrides its first sync flag.
    # Second run inherits the previous run's end and uses a signed composition offset.
    second_run = full(b"trun", (1 << 24) | 0xF00, uint(1, 9, 3, 0, (-4) & 0xFFFFFFFF))

    def first_fragment(offset):
        first_run = full(b"trun", 5, uint(2, offset, 0))
        return moof(1, header, clock, first_run, second_run)

    first_moof = first_fragment(len(first_fragment(0)) + 16)
    first = init + first_moof + box(b"mdat", b"abcdefg", extended=True)
    # The signed data offset points backwards into the preceding mdat. A later tfdt
    # sets the previous sample's duration when it supplies a later decode time.
    second_header = full(b"tfhd", 0x20000 | 0x38, uint(7, 6, 1, 0))
    second_clock = full(b"tfdt", 1 << 24, uint(start + 25, size=8))
    second = box(b"mdat", b"h") + moof(2, second_header, second_clock, full(b"trun", 1, uint(1, 0xFFFFFFFF)))
    third = box(b"mdat", b"ij") + moof(3, header, full(b"trun", 1, uint(1, 0xFFFFFFFE)))
    terminal = moof(4, header, full(b"tfdt", 1 << 24, uint(start + 41, size=8)))
    data = first + second + third + terminal
    track = ok(request(command, "track", data, 0), "Video")
    assert track[:6] == [7, "avc1", 32, 24, 1000, 5], track
    samples = (
        [start, start, 5, True, "ab"],
        [start + 5, start + 5, 5, False, "cd"],
        [start + 10, start + 6, 15, True, "efg"],
        [start + 25, start + 25, 6, True, "h"],
        [start + 31, start + 31, 10, False, "ij"],
    )
    for index, expected in enumerate(samples):
        assert ok(request(command, "sample", data, 0, index, len(expected[4])), "Coded") == expected
    assert request(command, "sample", data, 0, 2, 2) == refused("OutputLimit")
    assert request(command, "sample", data, 0, len(samples), 2) == refused("OutOfRange")
    assert request(command, "track", data[:-1], 0) == refused("Malformed")

    not_media = init + first_fragment(0) + box(b"mdat", b"abcdefg", extended=True)
    assert request(command, "sample", not_media, 0, 0, 2) == refused("Malformed")
    both_flag_fields = moof(1, header, full(b"trun", 0x404, uint(1, 0, 0)))
    assert request(command, "track", init + both_flag_fields, 0) == refused("Malformed")
    other_description = full(b"tfhd", 0x20002, uint(7, 2))
    assert request(command, "track", init + moof(1, other_description), 0) == refused("Unsupported")

    # The first fragment can extend the last sample of the classic table as well.
    classic = fixed_mp4(extensions=extensions)
    hybrid = classic + box(b"mdat", b"kl") + moof(1, header, full(b"tfdt", 0, uint(40)),
                                                 full(b"trun", 1, uint(1, 0xFFFFFFFE)))
    assert ok(request(command, "sample", hybrid, 0, 2, 2), "Coded") == [15, 13, 25, True, "ef"]
    assert ok(request(command, "sample", hybrid, 0, 3, 2), "Coded") == [40, 40, 5, False, "kl"]


with tempfile.TemporaryDirectory(prefix="stdlib-bmff-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["avif_pixels","av1_coeff","av1_cfl","av1_inter_block_header","av1_inter_frame","av1_inter_frame_pixels","av1_inter_pixels","av1_inter_reconstruct","av1_inter_tile","av1_mv_history","av1_video_picture","av1_video_pixels","jxl","mp4"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "media.amber").write_text("""module media layer app;
fn image(input: String, limit: Int) -> Result<avif.Image, avif.Error> effects {}
  requires limit >= 0;
{
  return avif.primary(input, limit);
}

fn image_sequence(input: String, limit: Int) -> Result<avif.Sequence, avif.Error> effects {}
  requires limit >= 0;
{
  return avif.sequence(input, limit);
}

fn sequence(input: String) -> Result<av1_sequence.Header, av1_sequence.Error> effects {} {
  return av1_sequence.read(input);
}

fn obu(input: String, offset: Int) -> av1_obu.Unit effects {} {
  return av1_obu.read(input, offset);
}

fn key_frame(input: String) -> Result<av1_frame.Header, av1_frame.Error> effects {} {
  return av1_frame.read(input);
}

fn tiles(input: String, width: Int, height: Int, large: Bool) -> av1_tiles.Parsed effects {} {
  return av1_tiles.read(input, 0, width, height, large);
}

fn quantized_frame(input: String) -> Result<av1_frame.Quantized, av1_frame.Error> effects {} {
  return av1_frame.quantized(input);
}

fn quantizer(input: String, position: Int, mono: Bool, separate: Bool) -> av1_quant.Parsed effects {} {
  return av1_quant.read(input, position, mono, separate);
}

fn segment_parameters(input: String, position: Int, base: Int, zero: Bool, intrabc: Bool) -> av1_segments.Parsed effects {} {
  return av1_segments.read(input, position, base, zero, intrabc);
}

fn complete_frame(input: String) -> Result<av1_frame.Complete, av1_frame.Error> effects {} {
  return av1_frame.complete(input);
}

fn tile_offset(input: String, position: Int) -> Int effects {} {
  return av1_frame.tile_offset(input, position);
}

fn film_grain(input: String, enabled: Bool, mono: Bool, sub: Bool) -> av1_grain.Parsed effects {} {
  return av1_grain.read(input, 0, enabled, mono, sub);
}

fn filters(input: String, mono: Bool, sub: Bool, large: Bool, loop_off: Bool, cdef_off: Bool, lr_off: Bool) -> av1_filters.Parsed effects {} {
  return av1_filters.read(input, 0, av1_filters.Options.Flags(mono, sub, large, loop_off, cdef_off, lr_off));
}

fn picture(input: String) -> Result<av1_picture.Picture, av1_frame.Error> effects {} {
  return av1_picture.open(input);
}

fn tile(input: String, picture: av1_picture.Picture, ordinal: Int, limit: Int) -> Result<av1_picture.Coded, av1_picture.Error> effects {}
  requires limit >= 0;
{
  return av1_picture.tile(input, picture, ordinal, limit);
}

fn entropy_open(data: String) -> av1_entropy.Decoder effects {} {
  return av1_entropy.open(data);
}

fn entropy_symbol(data: String, decoder: av1_entropy.Decoder, cdf: String, update: Bool) -> av1_entropy.Symbol effects {} {
  return av1_entropy.symbol(decoder, cdf, update);
}

fn entropy_literal(data: String, decoder: av1_entropy.Decoder, width: Int) -> av1_entropy.Literal effects {} {
  return av1_entropy.literal(decoder, width);
}

fn entropy_finish(data: String, decoder: av1_entropy.Decoder) -> Bool effects {} {
  return av1_entropy.finish(decoder);
}

fn partition_defaults(data: String) -> String effects {} {
  return av1_partition.defaults();
}

fn partition(data: String, decoder: av1_entropy.Decoder, model: String, width: Int, context: Int, right: Bool, bottom: Bool, update: Bool) -> av1_partition.Choice effects {} {
  return av1_partition.read(decoder, model, width, context, right, bottom, update);
}

fn blocks_open(data: String, width: Int, cols: Int, rows: Int, above: String, left: String, model: String, update: Bool) -> av1_blocks.Cursor effects {} {
  return av1_blocks.open(width, cols, rows, above, left, model, update);
}

fn block_next(data: String, cursor: av1_blocks.Cursor, decoder: av1_entropy.Decoder) -> av1_blocks.Step effects {} {
  return av1_blocks.next(cursor, decoder);
}

fn tile_start(input: String, picture: av1_picture.Picture, ordinal: Int, limit: Int) -> Result<av1_tile.First, av1_tile.Error> effects {}
  requires limit >= 0;
{
  return av1_tile.open(input, picture, ordinal, limit);
}

fn intra_defaults(data: String) -> String effects {} {
  return av1_intra.defaults();
}

fn intra_read(data: String, decoder: av1_entropy.Decoder, model: String, block: av1_intra.Block, neighbors: av1_intra.Neighbors, tools: av1_intra.Tools, update: Bool) -> av1_intra.ResultMode effects {} {
  return av1_intra.read(decoder, model, block, neighbors, tools, update);
}

fn intra_first(data: String, picture: av1_picture.Picture, decoder: av1_entropy.Decoder, width: Int, height: Int) -> av1_intra.ResultMode effects {} {
  return av1_tile.predict_first(data, picture, decoder, width, height);
}

fn transform_defaults(input: String) -> String effects {} { return av1_transform.defaults(); }

fn transform_read(input: String, decoder: av1_entropy.Decoder, model: String, index: Int, above: Int, left: Int, mode: Int, lossless: Bool, update: Bool) -> av1_transform.Step effects {} {
  return av1_transform.read(decoder, model, index, above, left, mode, lossless, update);
}

fn transform_chroma(input: String, index: Int, x: Bool, y: Bool, lossless: Bool) -> av1_transform.Size effects {} {
  return av1_transform.chroma_size(index, x, y, lossless);
}

fn transform_first(input: String, picture: av1_picture.Picture, mode: av1_intra.ResultMode, width: Int, height: Int) -> av1_transform.Step effects {} {
  return av1_tile.transform_first(picture, mode, width, height);
}

fn coefficient_defaults(input: String, base: Int) -> String effects {} { return av1_coeff.defaults(base); }

fn coefficient_skip(input: String, decoder: av1_entropy.Decoder, model: String, transform: Int, context: Int, update: Bool) -> av1_coeff.Step effects {} {
  return av1_coeff.all_zero(decoder, model, transform, context, update);
}

fn residual_type_defaults(data: String) -> String effects {} { return av1_residual.transform_defaults(); }
fn residual_end_defaults(data: String, q: Int) -> String effects {} { return av1_residual.end_defaults(q); }

fn residual_type(data: String, decoder: av1_entropy.Decoder, model: String, size: Int, y: Int, filter: Int, q: Int, reduced: Bool, update: Bool) -> av1_residual.Symbol effects {} {
  return av1_residual.intra_type(decoder, model, size, y, filter, q, reduced, update);
}

fn residual_end(data: String, decoder: av1_entropy.Decoder, model: String, size: Int, kind: Int, chroma: Bool, update: Bool) -> av1_residual.Symbol effects {} {
  return av1_residual.read_end(decoder, model, size, kind, chroma, update);
}

fn residual_first(data: String, picture: av1_picture.Picture, mode: av1_intra.ResultMode, transform: av1_transform.Step, width: Int, height: Int) -> av1_residual.Header effects {} {
  return av1_tile.residual_first(picture, mode, transform, width, height);
}

fn levels_first(data: String, picture: av1_picture.Picture, transform: av1_transform.Step, header: av1_residual.Header) -> av1_levels.Block effects {} {
  return av1_tile.levels_first(picture, transform, header);
}

fn levels_defaults(data: String, q: Int) -> String effects {} { return av1_levels.defaults(q); }

fn levels_scan(data: String, tx: Int, kind: Int) -> av1_scan.Geometry effects {} { return av1_scan.geometry(tx, kind); }

fn levels_read(data: String, decoder: av1_entropy.Decoder, model: String, tx: Int, kind: Int, end: Int, chroma: Bool, dc: Int, update: Bool) -> av1_levels.Block effects {} {
  return av1_levels.read(decoder, model, tx, kind, end, chroma, dc, update);
}

fn dequant_steps(data: String, depth: Int, qindex: Int, dc_delta: Int, ac_delta: Int) -> av1_dequant.Steps effects {} {
  return av1_dequant.multipliers(depth, qindex, dc_delta, ac_delta);
}

fn quant_weights(data: String, level: Int, chroma: Bool, tx: Int) -> av1_quant_matrix.Matrix effects {} {
  return av1_quant_matrix.weights(level, chroma, tx);
}

fn dequant(data: String, tx: Int, kind: Int, depth: Int, qindex: Int, dc_delta: Int, ac_delta: Int, weights: String) -> av1_dequant.Block effects {} {
  return av1_dequant.apply(data, tx, kind, depth, qindex, dc_delta, ac_delta, weights);
}

fn dequant_plane(data: String, settings: av1_quant.Parameters, tx: Int, kind: Int, depth: Int, qindex: Int, plane: Int, lossless: Bool) -> av1_dequant.Block effects {} {
  return av1_dequant.for_plane(data, settings, tx, kind, depth, qindex, plane, lossless);
}

fn dequant_first(data: String, picture: av1_picture.Picture, transform: av1_transform.Step, header: av1_residual.Header, levels: av1_levels.Block, depth: Int) -> av1_dequant.Block effects {} {
  return av1_tile.dequant_first(picture, transform, header, levels, depth);
}

fn inverse(data: String, tx: Int, kind: Int, depth: Int, lossless: Bool) -> av1_inverse.Block effects {} {
  return av1_inverse.apply(data, tx, kind, depth, lossless);
}

fn inverse_first(data: String, picture: av1_picture.Picture, transform: av1_transform.Step, header: av1_residual.Header, coefficients: av1_dequant.Block, depth: Int) -> av1_inverse.Block effects {} {
  return av1_tile.inverse_first(picture, transform, header, coefficients, depth);
}

fn compose(data: String, residual: av1_inverse.Block, depth: Int) -> av1_reconstruct.Block effects {} {
  return av1_reconstruct.compose(data, residual, depth);
}

fn reconstruct_first(data: String, mode: av1_intra.ResultMode, residual: av1_inverse.Block) -> av1_reconstruct.Block effects {} {
  return av1_tile.reconstruct_first(data, mode, residual);
}

fn lossless_image(data: String, limit: Int) -> av1_lossless_mono.Frame effects {} {
  return avif_pixels.decode_lossless_mono(data, limit);
}

fn lossless_color(data: String, limit: Int) -> av1_lossless.Frame effects {} {
  return avif_pixels.decode_lossless(data, limit);
}

fn decode_image(data: String, limit: Int) -> av1_lossless.Frame effects {} {
  return avif_pixels.decode(data, limit);
}

fn image_photo(data: String, limit: Int) -> Result<avif.Photo, avif.Error> effects {} {
  return avif.photo(data, limit);
}

fn decode_image_alpha(data: String, limit: Int) -> avif_pixels.AlphaFrame effects {} {
  return avif_pixels.decode_with_alpha(data, limit);
}

fn intra_pixels(data: String, mode: Int, delta: Int, w: Int, h: Int, depth: Int, above: String, left: String, corner: Int, filters: Bool, smooth: Bool) -> av1_intra_predict.Block effects {} {
  return av1_intra_predict.predict(mode, delta, w, h, depth, above, left, corner, filters, smooth);
}

fn filtered_pixels(data: String, mode: Int, w: Int, h: Int, depth: Int, above: String, left: String, corner: Int) -> av1_intra_predict.Block effects {} {
  return av1_intra_predict.filtered(mode, w, h, depth, above, left, corner);
}

fn video_start(sequence: String) -> Option<av1_video_header.State> effects {}
  decreases 8 * text.length(sequence) + 108;
{
  return match (av1_sequence.payload(sequence)) {
    Err(error) => Option::<av1_video_header.State>.None,
    Ok(header) => Option::<av1_video_header.State>.Some(av1_video_header.start(header)),
  };
}

fn video_header(payload: String, decoder: av1_video_header.State, temporal: Int, spatial: Int) -> Result<av1_video_header.Step, av1_video_header.Error> effects {}
  decreases 262;
{
  return av1_video_header.read(decoder, payload, temporal, spatial);
}

fn open_video(sequence: String) -> Option<av1_video_picture.State> effects {}
  decreases 8 * text.length(sequence) + 108;
{
  return match (av1_sequence.payload(sequence)) {
    Err(error) => Option::<av1_video_picture.State>.None,
    Ok(header) => Option::<av1_video_picture.State>.Some(av1_video_picture.start(header)),
  };
}

fn video_picture(data: String, decoder: av1_video_picture.State, position: Int) -> Result<av1_video_picture.Step, av1_video_picture.Error> effects {}
  decreases 16 * text.length(data) + 16464;
{
  return av1_video_picture.read(decoder, data, position);
}

fn first_video_tile(data: String, directory: String, layout: av1_tiles.Layout, size: Int, update: Bool) -> av1_blocks.Step effects {}
  decreases 166;
{
  return match (av1_tile_begin.read(data, directory, layout, 0, size, av1_partition.defaults(), update)) {
    Invalid => av1_blocks.Step.Invalid,
    Open(column, row, decoder, cursor) => av1_blocks.next(cursor, decoder),
  };
}

fn video_block_flags(data: String, decoder: av1_entropy.Decoder, update: Bool, cdef: Int) -> av1_inter_block_header.Inter effects {}
  decreases 75;
{
  return match (av1_inter_block_header.skip(decoder, av1_inter_block_header.defaults(), update, false, false, 0, 0)) {
    Invalid => av1_inter_block_header.Inter.Invalid,
    Flags(mode, skip, next, after) => if (skip || cdef < 0) {
        av1_inter_block_header.inter(next, after, update, av1_inter_block_header.Force.Infer, 0)
      } else { match (av1_entropy.literal(next, cdef)) {
          Invalid => av1_inter_block_header.Inter.Invalid,
          Read(index, more) => av1_inter_block_header.inter(more, after, update, av1_inter_block_header.Force.Infer, 0),
        } },
  };
}

fn block_references(data: String, model: String, update: Bool, selection: av1_ref_choice.Selection,
  above: av1_ref_choice.Neighbor, left: av1_ref_choice.Neighbor) -> av1_ref_choice.Parsed effects {}
  decreases 51;
{
  return av1_ref_choice.read(av1_entropy.open(data), if (text.length(model) == 0) { av1_ref_choice.defaults() } else { model },
    update, selection, above, left);
}

fn block_motion(data: String, decoder: av1_entropy.Decoder, update: Bool, selection: av1_inter_motion.Selection,
  precision: av1_mv.Precision) -> av1_inter_motion.Parsed effects {}
  decreases 60;
{
  let models = av1_inter_motion.defaults();
  let refs = av1_inter_motion.references(decoder, models, update, selection, av1_ref_choice.Neighbor.Missing, av1_ref_choice.Neighbor.Missing);
  return match (refs) {
    Invalid => av1_inter_motion.Parsed.Invalid,
    Refs(first, second, next, bank) => first_block_motion(refs, models, update, selection, second != 0, precision),
  };
}

private fn first_block_motion(refs: av1_ref_choice.Parsed, models: av1_inter_motion.Models, update: Bool,
  selection: av1_inter_motion.Selection, compound: Bool, precision: av1_mv.Precision) -> av1_inter_motion.Parsed effects {}
  decreases 59;
{
  return match (av1_inter_mode.contexts(0, 0, false, false, if (compound) { "\x00\x00" } else { "" })) {
    None => av1_inter_motion.Parsed.Invalid,
    Some(contexts) => av1_inter_motion.selected(refs, models, update, selection, contexts, precision),
  };
}

fn mv_stack(data: String, scene: av1_mv_spatial.Scene, block: av1_mv_scan.Region, target: av1_mv_neighbor.Target,
  signs: String) -> av1_mv_spatial.Located effects {}
  decreases 152;
{
  return av1_mv_spatial.find(scene, block, target, signs);
}

fn global_vector(data: String, reference: Int, block: av1_mv_scan.Region, precision: av1_mv.Precision) -> av1_mv_global.Projected effects {}
  decreases 6;
{
  return av1_mv_global.project(data, reference, block, precision);
}

fn reference_signs(data: String, period: Int, current: Int) -> Option<String> effects {}
  decreases 9;
{
  return av1_mv_global.sign_bias(data, period, current);
}

fn vector_block(data: String, decoder: av1_entropy.Decoder, update: Bool, selection: av1_inter_motion.Selection,
  scene: av1_mv_spatial.Scene, region: av1_mv_scan.Region, frame: av1_inter_vectors.Frame) -> av1_inter_vectors.Block effects {}
  decreases 155;
{
  return av1_inter_vectors.read_spatial(decoder, av1_inter_motion.defaults(), update, selection, scene, region, frame);
}

fn motion_estimate(hints: String, cols: Int, rows: Int, order: Int, period: Int, sources: av1_mv_estimate.References, limit: Int)
  -> av1_mv_field.Field effects {}
  decreases limit + 224;
  requires limit >= 0;
{
  return av1_mv_estimate.estimate(av1_mv_estimate.Picture.Order(cols, rows, order, period, hints), sources, limit);
}

fn mv_temporal_stack(data: String, scene: av1_mv_spatial.Scene, block: av1_mv_scan.Region, target: av1_mv_neighbor.Target,
  signs: String, temporal: av1_mv_spatial.Temporal) -> av1_mv_spatial.Located effects {}
  decreases 151;
{
  return av1_mv_spatial.find_with(scene, block, target, signs, temporal);
}

fn motion_save_field(hints: String, field: av1_mv_field.Field, block: av1_mv_scan.Region, first: Int, second: Int,
  vectors: av1_mv_candidates.Pair, order: Int, period: Int) -> av1_mv_field.Field effects {}
  decreases 21;
{
  return av1_mv_field.save(field, block, first, second, vectors, hints, order, period);
}

fn motion_save_history(data: String, history: av1_mv_history.History, mask: Int, order: Int, saved: av1_mv_estimate.Saved)
  -> av1_mv_history.History effects {}
  decreases 2;
{
  return av1_mv_history.save(history, mask, order, saved);
}

fn motion_prepare(slots: String, history: av1_mv_history.History, cols: Int, rows: Int, current: Int, period: Int, limit: Int)
  -> av1_mv_history.Prepared effects {}
  decreases limit + 225;
  requires limit >= 0;
{
  return av1_mv_history.project(history, slots, cols, rows, current, period, limit);
}

fn temporal_block(data: String, decoder: av1_entropy.Decoder, selection: av1_inter_motion.Selection,
  scene: av1_mv_spatial.Scene, region: av1_mv_scan.Region, frame: av1_inter_vectors.Frame, temporal: av1_mv_spatial.Temporal)
  -> av1_inter_vectors.Block effects {}
  decreases 154;
{
  return av1_inter_vectors.read(decoder, av1_inter_motion.defaults(), false, selection, scene, region, frame, temporal);
}

fn inter_tools_config(data: String, sequence: av1_sequence.Header, picture: av1_video_picture.Picture) -> Option<av1_inter_tail.Frame> effects {}
  decreases 3;
{
  return av1_inter_frame.configuration(sequence, picture, data);
}

fn inter_tools(data: String, decoded: av1_inter_vectors.Block, update: Bool, frame: av1_inter_tail.Frame, block: av1_mv_scan.Region,
  features: av1_inter_tail.Features, edges: av1_inter_tail.Edges) -> av1_inter_tail.Parsed effects {}
  decreases 82;
{
  return av1_inter_tail.read(decoded, av1_inter_tail.defaults(), update, frame, block, features, edges);
}

fn local_motion_evidence(data: String, scene: av1_mv_spatial.Scene, block: av1_mv_scan.Region, ref_id: Int,
  motion: av1_mv_candidates.Vector) -> av1_local_motion.Evidence effects {}
  decreases 75;
{
  return av1_local_motion.analyze(scene, block, ref_id, motion);
}

fn spatial_inter_tools(data: String, decoded: av1_inter_vectors.Block, update: Bool, frame: av1_inter_tail.Frame, block: av1_mv_scan.Region,
  skip: Bool, scaled: Bool, edges: av1_inter_tail.Edges) -> av1_inter_tail.Spatial effects {}
  decreases 84;
{
  return av1_inter_tail.read_spatial(decoded, av1_inter_tail.defaults(), update, frame, block, skip, scaled, edges);
}

fn predict_spatial_inter(data: String, width: Int, height: Int, current: av1_inter_pixels.Destination, region: av1_inter_pixels.Region,
  decoded: av1_inter_vectors.Block, parsed: av1_inter_tail.Spatial, frame: av1_inter_tail.Frame) -> av1_inter_pixels.ResultPixels effects {}
  decreases 34068;
{
  return match (parsed) {
    Invalid => av1_inter_pixels.ResultPixels.Invalid,
    Block(prediction, after, models, fit) => match (decoded) {
      Invalid => av1_inter_pixels.ResultPixels.Invalid,
      Decoded(first, second, mode, index, vectors, decoder, motion_models, scene) => av1_inter_pixels.predict_frame(
        av1_inter_pixels.Reference.Plane(data, width, height), av1_inter_pixels.Reference.Missing, current, region, vectors,
        prediction, av1_inter_pixels.Distance.Order(1, 0, 0, 0), av1_inter_pixels.spatial_frame(decoded, frame, fit)),
    },
  };
}

fn predict_inter_pixels(data: String, left: av1_inter_pixels.Reference, right: av1_inter_pixels.Reference, current: av1_inter_pixels.Destination,
  region: av1_inter_pixels.Region, vectors: av1_mv_candidates.Pair, prediction: av1_inter_tail.Prediction,
  distance: av1_inter_pixels.Distance) -> av1_inter_pixels.ResultPixels effects {}
  decreases 34069;
{
  return av1_inter_pixels.predict(left, right, current, region, vectors, prediction, distance);
}

fn predict_inter_frame_pixels(data: String, left: av1_inter_pixels.Reference, right: av1_inter_pixels.Reference,
  current: av1_inter_pixels.Destination, region: av1_inter_pixels.Region, vectors: av1_mv_candidates.Pair,
  prediction: av1_inter_tail.Prediction, distance: av1_inter_pixels.Distance, frame: av1_inter_pixels.Frame)
-> av1_inter_pixels.ResultPixels effects {}
  decreases 34068;
{
  return av1_inter_pixels.predict_frame(left, right, current, region, vectors, prediction, distance, frame);
}

fn warp_samples(data: String, width: Int, height: Int, block: av1_warp.Block, model: av1_warp.Matrix) -> Option<String> effects {}
  decreases 393;
{
  return av1_warp.predict(data, width, height, block, av1_warp.prepare(model));
}

fn inter_frame_pixels(data: String, sequence: av1_sequence.Header, picture: av1_video_picture.Picture, hints: String,
  refs: av1_inter_tile.References, qindex: Int, limit: Int) -> av1_inter_frame_pixels.Frame effects {}
  decreases 269012292 + 64 * limit + 8 * text.length(data);
  requires limit >= 0;
{
  return av1_inter_frame_pixels.read(data, sequence, picture, hints, av1_mv_spatial.Temporal.Disabled, refs, av1_inter_tile.defaults(qindex), limit);
}

fn video_begin(data: String) -> av1_video_pixels.State effects {} {
  return av1_video_pixels.start();
}

fn video_next(data: String, position: Int, prior_state: av1_video_pixels.State, limit: Int) -> av1_video_pixels.Step effects {} {
  return av1_video_pixels.read(data, position, prior_state, limit);
}

fn default_video_cdf(data: String) -> String effects {} {
  return av1_video_cdf.pack(av1_inter_tile.defaults(100));
}

fn inherited_video_cdf(data: String) -> Option<String> effects {} {
  return match (av1_video_cdf.inherited(data, av1_inter_tile.defaults(100))) {
    None => Option::<String>.None,
    Some(models) => Option::<String>.Some(av1_video_cdf.pack(models)),
  };
}

fn inter_tile(data: String, sequence: av1_sequence.Header, picture: av1_video_picture.Picture, ordinal: Int, hints: String,
  refs: av1_inter_tile.References, qindex: Int, limit: Int) -> av1_inter_tile.ResultTile effects {}
  decreases 64 * limit + 655375 + 8 * text.length(data);
  requires limit >= 0;
{
  return av1_inter_tile.read(data, sequence, picture, ordinal, hints, av1_mv_spatial.Temporal.Disabled, refs, av1_inter_tile.defaults(qindex), limit);
}

fn inter_tx_units(data: String, window: av1_inter_tx.Window, lossless: Bool) -> av1_inter_tx.Units effects {}
  decreases 2751;
{
  return av1_inter_tx.units(data, window, lossless);
}

fn inter_neighbor_transform(data: String, skip: Bool, right: Bool) -> av1_inter_tx.Window effects {}
  decreases 16386;
{
  let working = av1_inter_tile_edges.record(av1_inter_tile_edges.open(8, 8), av1_inter_tile_edges.Block.Shape(0, 0, 4, 2),
    data, av1_inter_tail.Neighbor.Inter(1, 0, 0, 0, 0, 0), false, skip);
  return av1_inter_tile_edges.transforms(working,
    if (right) { av1_inter_tile_edges.Block.Shape(4, 0, 4, 2) } else { av1_inter_tile_edges.Block.Shape(0, 2, 4, 2) }, true);
}

fn reconstruct_inter_luma(data: String, decoder: av1_entropy.Decoder, context: av1_coeff_context.Context, col: Int, row: Int,
  window: av1_inter_tx.Window, mode: Int, frame: av1_inter_reconstruct.Settings) -> av1_inter_reconstruct.ResultLuma effects {}
  decreases 16388;
{
  return match (frame) {
    Frame(depth, qindex, quant, reduced, lossless, skip, update) =>
    av1_inter_reconstruct.luma(decoder, av1_inter_tx.defaults(), av1_coeff_stream.video_defaults(qindex), context, data,
      col, row, window, mode, frame),
  };
}

fn reconstruct_inter_block(data: String, u: String, v: String, decoder: av1_entropy.Decoder, contexts: av1_inter_reconstruct.Contexts,
  col: Int, row: Int, window: av1_inter_tx.Window, mode: Int, frame: av1_inter_reconstruct.Settings,
  sampling: av1_inter_reconstruct.Subsampling) -> av1_inter_reconstruct.ResultBlock effects {}
  decreases 16389;
{
  return match (frame) {
    Frame(depth, qindex, quant, reduced, lossless, skip, update) =>
    av1_inter_reconstruct.block(decoder, av1_inter_tx.defaults(), av1_coeff_stream.video_defaults(qindex), contexts,
      av1_inter_reconstruct.Samples.Planes(data, u, v), col, row, window, mode, frame, sampling),
  };
}

fn inter_chroma_units(data: String, col: Int, row: Int, window: av1_inter_tx.Window, mono: Bool, sx: Bool, sy: Bool, lossless: Bool,
  chunk_x: Int, chunk_y: Int) -> av1_inter_chroma.Units effects {}
  decreases 259;
{
  return av1_inter_chroma.units(av1_inter_chroma.open(col, row, window, mono, sx, sy, lossless), chunk_x, chunk_y);
}

fn inter_prediction(data: String, width: Int, height: Int, x: Int, y: Int, w: Int, h: Int,
  dx: Int, dy: Int, hf: Int, vf: Int, depth: Int, compound: Bool) -> Option<String> effects {} {
  return av1_inter_prediction.predict(data, width, height, av1_inter_prediction.Block.At(x, y, w, h, dx, dy, hf, vf, depth, compound));
}

fn inter_scale(current: Int, reference: Int, origin: Int, motion: Int, subsampled: Bool) -> Option<av1_inter_prediction.Sampling> effects {} {
  return av1_inter_prediction.scale(av1_inter_prediction.Axis.Motion(current, reference, origin, motion, subsampled));
}

fn inter_pixels(data: String, depth: Int, blend: av1_inter_prediction.Blend) -> Option<String> effects {} {
  return av1_inter_prediction.pixels(data, depth, blend);
}

fn cfl_pixels(data: String, chroma: String, lw: Int, lh: Int, w: Int, h: Int, sx: Bool, sy: Bool, alpha: Int, depth: Int) -> av1_cfl.Block effects {} {
  return av1_cfl.predict(data, chroma, lw, lh, w, h, sx, sy, alpha, depth);
}

fn jpeg_xl(input: String, limit: Int) -> Result<jxl.Image, jxl.Error> effects {}
  requires limit >= 0;
{
  return jxl.codestream(input, limit);
}

fn jpeg_xl_metadata(input: String, limit: Int) -> Result<jxl.Metadata, jxl.Error> effects {}
  requires limit >= 0;
{
  return jxl.metadata(input, limit);
}

fn jpeg_xl_frame(input: String, limit: Int) -> Result<jxl.Frame, jxl.Error> effects {}
  requires limit >= 0;
{
  return jxl.first_frame(input, limit);
}

fn jpeg_xl_decode(input: String, limit: Int, pixel_limit: Int) -> Result<jxl.Pixels, jxl.Error> effects {}
  requires limit >= 0 && pixel_limit >= 0;
{
  return jxl.decode(input, limit, pixel_limit);
}

fn jpeg_xl_group(input: String, limit: Int, index: Int, group_limit: Int) -> Result<String, jxl.Error> effects {}
  requires limit >= 0 && group_limit >= 0;
{
  return match (jxl.first_frame(input, limit)) {
    Err(error) => Result::<String, jxl.Error>.Err(error),
    Ok(frame) => jxl.group(frame, index, group_limit),
  };
}

fn track(input: String, ordinal: Int) -> Result<mp4.Track, mp4.Error> effects {} {
  return mp4.video_track(input, ordinal);
}

fn sample(input: String, ordinal: Int, number: Int, limit: Int) -> Result<mp4.Sample, mp4.Error> effects {}
  requires limit >= 0;
{
  return mp4.video_sample(input, ordinal, number, limit);
}
""")
    native = work / ("media.exe" if windows else "media")
    guest = work / "media.wasm"
    cache = work / "proof-cache"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", native, timeout=1200)
    invoke([wasmtime, "run", "--dir", ".", component],
           "build", project.as_posix(), "--cache", cache.as_posix(),
           "--aot", "--target", "wasm32-wasip3", "-o", guest.as_posix(), timeout=1200)
    for command in ([str(native)], [wasmtime, "run", "--dir", ".", str(guest)]):
        avif_tests(command)
        avif_alpha_tests(command)
        av1_tests(command)
        frame_tests(command)
        quantization_tests(command)
        filter_tests(command)
        tile_group_tests(command)
        entropy_tests(command)
        superblock_tests(command)
        first_tile_block_tests(command)
        intra_tests(command)
        first_intra_tests(command)
        transform_tests(command)
        first_transform_tests(command)
        residual_tests(command)
        first_residual_tests(command)
        levels_tests(command)
        dequantization_tests(command)
        inverse_tests(command)
        lossless_reconstruction_tests(command)
        lossless_image_tests(command)
        lossless_color_tests(command)
        lossy_image_tests(command)
        delta_q_key_tests(command)
        delta_lf_key_tests(command)
        segmented_image_tests(command)
        lossless_segment_tests(command)
        filtered_image_tests(command)
        superres_image_tests(command)
        restored_image_tests(command)
        intra_prediction_tests(command)
        cfl_tests(command)
        inter_prediction_tests(command)
        video_header_tests(command)
        video_picture_tests(command)
        video_motion_tests(command)
        spatial_motion_tests(command)
        temporal_motion_tests(command)
        inter_tools_tests(command)
        inter_luma_tests(command)
        inter_color_tests(command)
        warp_tests(command)
        local_warp_tests(command)
        inter_tile_tests(command)
        inter_frame_tests(command)
        video_stream_tests(command)
        jxl_tests(command)
        jxl_frame_tests(command)
        jxl_pixel_tests(command)
        jxl_multigroup_tests(command)
        jxl_scheduled_tests(command)
        jxl_vardct_tests(command)
        jxl_vardct_progressive_tests(command)
        jxl_vardct_precision_tests(command)
        jxl_epf_tests(command)
        mp4_tests(command)
        fragment_mp4_tests(command)
        fragment_field_tests(command)

print("Amber AV1, AVIF, JPEG XL and MP4 payloads and metadata match independent fixtures")
