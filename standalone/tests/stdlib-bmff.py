import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(value).resolve()) for value in sys.argv[1:])
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}
fixtures = Path(__file__).resolve().with_name("bmff-fixtures")


def invoke(command, *arguments, request=None):
    command = [*command, *map(str, arguments)]
    outcome = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=360)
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


def avif_idat(coded, method=1, protection=0, association=3):
    item = 65542
    config = bytes.fromhex("81000c00")
    handle = full(b"hdlr", 0, bytes(4) + b"pict" + bytes(12) + b"\0")
    primary = full(b"pitm", 1 << 24, uint(item))
    info = full(b"infe", 3 << 24, uint(item) + uint(protection, size=2) + b"av01primary\0")
    items = full(b"iinf", 1 << 24, uint(1) + info)
    # Extended-size UUID property and a 16-bit essential association index.
    properties = box(b"ipco", box(b"uuid", bytes(16) + b"opaque", extended=True)
                     + full(b"ispe", 0, uint(32, 24)) + box(b"av1C", config))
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

    assert request(command, "image", fixture[:-1], len(coded)) == refused("Malformed")
    assert request(command, "image", avif_idat(coded, method=2), len(coded)) == refused("Unsupported")
    assert request(command, "image", avif_idat(coded, protection=1), len(coded)) == refused("Unsupported")
    assert request(command, "image", avif_idat(coded, association=4), len(coded)) == refused("Malformed")
    assert request(command, "image", box(b"ftyp", b"avis" + bytes(4)), len(coded)) == refused("Unsupported")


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


def visual_entry(codec=b"avc1", reference=1):
    base = bytes(6) + uint(reference, size=2) + bytes(16) + uint(32, 24, size=2) + bytes(50)
    config_tag = {b"avc1": b"avcC", b"avc3": b"avcC", b"hvc1": b"hvcC", b"hev1": b"hvcC",
                  b"av01": b"av1C", b"vp08": b"vpcC", b"vp09": b"vpcC"}[codec]
    return box(codec, base + box(config_tag, b"\x01test"))


def fixed_mp4(offset=16, fragment=False, reference=1, codec=b"avc1"):
    handle = full(b"hdlr", 0, bytes(4) + b"vide" + bytes(12) + b"\0")
    description = full(b"stsd", 0, uint(1) + visual_entry(codec, reference))
    locations = full(b"co64", 0, uint(1) + uint(offset, size=8))
    sizes = full(b"stsz", 0, uint(2, 3))
    mapping = full(b"stsc", 0, uint(1, 1, 3, 1))
    decode_time = full(b"stts", 0, uint(2, 1, 5, 2, 10))
    composition_time = full(b"ctts", 1 << 24, uint(2, 1, 0, 2, 4294967294))
    tables = box(b"stbl", description + locations + sizes + mapping + decode_time + composition_time)
    local_url = full(b"url ", 1, b"")
    external_url = full(b"url ", 0, b"remote\0")
    data_info = box(b"dinf", full(b"dref", 0, uint(2) + local_url + external_url))
    media_info = box(b"minf", data_info + tables)
    clock = full(b"mdhd", 1 << 24, bytes(16) + uint(1000) + bytes(12))
    track = full(b"tkhd", 1 << 24, bytes(16) + uint(7) + bytes(60))
    movie = box(b"moov", (box(b"mvex", b"") if fragment else b"")
                + box(b"trak", track + box(b"mdia", clock + handle + media_info)))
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
    assert request(command, "track", fixed_mp4(fragment=True), 0) == refused("Unsupported")
    assert request(command, "sample", fixed_mp4(reference=2), 0, 0, 2) == refused("Unsupported")
    for codec in (b"avc3", b"hvc1", b"hev1", b"av01", b"vp08", b"vp09"):
        video = fixed_mp4(codec=codec)
        track = ok(request(command, "track", video, 0), "Video")
        assert track[1] == codec.decode() and binary(track[6]) == b"\x01test"
        assert ok(request(command, "sample", video, 0, 2, 2), "Coded") == [15, 13, 10, True, "ef"]


with tempfile.TemporaryDirectory(prefix="stdlib-bmff-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["avif","jxl","mp4"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "media.amber").write_text("""module media layer app;
fn image(input: String, limit: Int) -> Result<avif.Image, avif.Error> effects {}
  requires limit >= 0;
{
  return avif.primary(input, limit);
}

fn jpeg_xl(input: String, limit: Int) -> Result<jxl.Image, jxl.Error> effects {}
  requires limit >= 0;
{
  return jxl.codestream(input, limit);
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
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", native)
    invoke([wasmtime, "run", "--dir", ".", component],
           "build", project.as_posix(), "--cache", cache.as_posix(),
           "--aot", "--target", "wasm32-wasip3", "-o", guest.as_posix())
    for command in ([str(native)], [wasmtime, "run", "--dir", ".", str(guest)]):
        avif_tests(command)
        jxl_tests(command)
        mp4_tests(command)

print("Amber AVIF, JPEG XL and MP4 payloads and metadata match independent fixtures")
