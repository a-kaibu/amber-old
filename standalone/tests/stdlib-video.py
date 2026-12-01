import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(value).resolve()) for value in sys.argv[1:])
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}
fixtures = Path(__file__).resolve().with_name("video-fixtures")


def invoke(command, *arguments, request=None):
    command = [*command, *map(str, arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=360)
    assert result.returncode == 0, (command, result.returncode, result.stderr, result.stdout[:300])
    return result.stdout


def request(command, function, *values):
    arguments = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    wire = json.dumps({"function": "video." + function, "args": arguments}).encode()
    return json.loads(invoke(command, request=wire))


def ok(response, tag):
    assert response["tag"] == "Ok", response
    value, = response["values"]
    assert value["tag"] == tag, value
    return value["values"]


def refused(error):
    return {"tag": "Err", "values": [error]}


def octets(value):
    return bytes.fromhex(value["bytes"]) if isinstance(value, dict) else value.encode()


def compare_rgb(actual, expected):
    errors = [abs(a - b) for a, b in zip(actual, expected, strict=True)]
    assert max(errors) <= 4 and sum(errors) <= 2 * len(errors), (max(errors), sum(errors) / len(errors))


def strip_huffman(jpeg):
    assert jpeg[:2] == b"\xff\xd8"
    kept = bytearray(jpeg[:2])
    offset = 2
    while jpeg[offset:offset+2] != b"\xff\xda":
        assert jpeg[offset] == 255
        end = offset + 2 + int.from_bytes(jpeg[offset+2:offset+4], "big")
        if jpeg[offset+1] != 196:
            kept.extend(jpeg[offset:end])
        offset = end
    kept.extend(jpeg[offset:])
    assert len(kept) < len(jpeg)
    return bytes(kept)


def chunk(tag, payload):
    return tag + struct.pack("<I", len(payload)) + payload + bytes(len(payload) % 2)


def list_chunk(kind, *chunks):
    return chunk(b"LIST", kind + b"".join(chunks))


def headers(sample_size=0, flags=0, rate=30000, codec=b"MJPG"):
    main = bytearray(56)
    struct.pack_into("<I", main, 12, flags)
    struct.pack_into("<I", main, 16, 3)
    struct.pack_into("<I", main, 24, 1)
    stream = bytearray(56)
    stream[:8] = b"vids" + codec
    struct.pack_into("<7I", stream, 20, 1001, rate, 2, 3, 0, 0, sample_size)
    bitmap = struct.pack("<IiiHH4s5I", 40, 32, 24, 1, 24, codec, 0, 0, 0, 0, 0)
    # BITMAPINFOHEADER has four DWORDs after biSizeImage.
    return list_chunk(b"hdrl", chunk(b"avih", main),
                      list_chunk(b"strl", chunk(b"strh", stream), chunk(b"strf", bitmap)))


def synthetic(command, encoded, reference):
    record = list_chunk(b"rec ", chunk(b"01wb", b"ignored"), chunk(b"00dc", strip_huffman(encoded)))
    movi = list_chunk(b"movi", chunk(b"JUNK", b"x"), record, chunk(b"00dc", b""))
    extension = chunk(b"RIFF", b"AVIX" + list_chunk(b"movi", chunk(b"00dc", encoded)))
    data = chunk(b"RIFF", b"AVI " + headers() + movi) + extension
    assert ok(request(command, "avi_track", data, 0), "Video") == [0, "MJPG", 32, 24, 30000, 1001, 2002, 3]
    for index in (0, 2):
        frame = ok(request(command, "avi_frame", data, 0, index, len(encoded), 768), "Pixels")
        assert frame[:5] == [2002 + index * 1001, 1001, 32, 24, 3]
        assert octets(frame[5]) == reference
    assert ok(request(command, "avi_sample", data, 0, 1, 0), "Coded") == [3003, 1001, ""]
    assert request(command, "avi_frame", data, 0, 1, 0, 768) == refused("Dropped")
    assert request(command, "avi_sample", data, 0, 3, 4096) == refused("OutOfRange")
    assert request(command, "avi_track", data[:-1], 0) == refused("Malformed")

    for changes, error in (({"flags": 32}, "Unsupported"), ({"sample_size": 1}, "Unsupported"),
                           ({"rate": 0}, "Malformed")):
        invalid = chunk(b"RIFF", b"AVI " + headers(**changes) + movi)
        assert request(command, "avi_track", invalid, 0) == refused(error)
    invalid_record = list_chunk(b"rec ", list_chunk(b"rec ", chunk(b"00dc", encoded)))
    invalid_list = list_chunk(b"movi", invalid_record)
    assert request(command, "avi_track", chunk(b"RIFF", b"AVI " + headers() + invalid_list), 0) == refused("Malformed")

    wrong_codec = chunk(b"RIFF", b"AVI " + headers(codec=b"XVID") + movi)
    assert request(command, "avi_frame", wrong_codec, 0, 0, len(encoded), 768) == refused("Unsupported")


def read_chunks(data, start, end):
    chunks = []
    while start < end:
        tag, size = struct.unpack_from("<4sI", data, start)
        first = start + 8
        stop = first + size
        assert stop + size % 2 <= end
        if size % 2:
            assert data[stop] == 0
        chunks.append((tag, start, data[first:stop]))
        start = stop + size % 2
    assert start == end
    return chunks


def writer_tests(command):
    width, height, count = 17, 9, 3
    colors = (bytes((16, 100, 214)), bytes((128, 128, 128)), bytes((40, 219, 53)))
    pixels = b"".join(color * (width * height) for color in colors)
    args = (width, height, 3, pixels, 30000, 1001, 90)
    response = request(command, "encode_avi", *args, 20000)
    assert response["tag"] == "Ok", response
    contents = octets(response["values"][0])
    [(riff, start, body)] = read_chunks(contents, 0, len(contents))
    assert (riff, start, body[:4]) == (b"RIFF", 0, b"AVI ")
    [(hdr, _, header), (movie, _, movi), (idx, _, index)] = read_chunks(body, 4, len(body))
    assert (hdr, header[:4], movie, movi[:4], idx) == (b"LIST", b"hdrl", b"LIST", b"movi", b"idx1")
    packets = read_chunks(movi, 4, len(movi))
    entries = list(struct.iter_unpack("<4sIII", index))
    assert len(packets) == len(entries) == count
    assert {len(encoded) % 2 for _, _, encoded in packets} == {0, 1}, "The fixture must cover both padding cases"
    assert ok(request(command, "avi_track", contents, 0), "Video") == [0, "MJPG", width, height, 30000, 1001, 0, count]
    for number, ((tag, offset, encoded), entry) in enumerate(zip(packets, entries, strict=True)):
        assert tag == b"00dc" and entry == (tag, 0x10, offset, len(encoded))
        assert encoded.startswith(b"\xff\xd8") and encoded.endswith(b"\xff\xd9")
        frame = ok(request(command, "avi_frame", contents, 0, number, len(encoded), width * height), "Pixels")
        assert frame[:5] == [number * 1001, 1001, width, height, 3]
        compare_rgb(octets(frame[5]), colors[number] * (width * height))

    exact = request(command, "encode_avi", *args, len(contents))
    assert exact["tag"] == "Ok" and octets(exact["values"][0]) == contents
    assert request(command, "encode_avi", *args, len(contents) - 1) == refused("OutputLimit")
    assert request(command, "encode_avi", *args, 231) == refused("OutputLimit")
    assert request(command, "encode_avi", width, height, 3, pixels[:-1], 30000, 1001, 90, 20000) == refused("InvalidVideo")
    assert request(command, "encode_avi", width, height, 3, pixels, 0, 1001, 90, 20000) == refused("InvalidVideo")
    assert request(command, "encode_avi", *args[:-1], 101, 20000) == refused("InvalidQuality")

    gray = bytes((79,)) * 64
    mono = request(command, "encode_avi", 8, 8, 1, gray, 5, 1, 85, 20000)
    assert mono["tag"] == "Ok", mono
    frame = ok(request(command, "avi_frame", octets(mono["values"][0]), 0, 0, 4096, 64), "Pixels")
    assert frame[:5] == [0, 1, 8, 8, 1]
    compare_rgb(octets(frame[5]), gray)


def verify(command):
    # FFmpeg testsrc, 32x24 at 5 fps, encoded as 4:4:4 Motion JPEG. The MOV is
    # a lossless remux of the AVI video stream. FFprobe supplies packet ranges.
    avi = (fixtures / "mjpeg.avi").read_bytes()
    mov = (fixtures / "mjpeg.mov").read_bytes()
    reference = (fixtures / "mjpeg.rgb").read_bytes()
    assert ok(request(command, "avi_track", avi, 0), "Video") == [1, "MJPG", 32, 24, 5, 1, 0, 3]
    assert ok(request(command, "mov_track", mov, 0), "Video") == [1, "jpeg", 32, 24, 10240, 3, ""]
    assert request(command, "avi_track", avi, 1) == refused("OutOfRange")
    packets = ((11022, 36, 1488), (13550, 1524, 1489), (17112, 3013, 1491))
    for index, (avi_offset, mov_offset, size) in enumerate(packets):
        avi_sample = ok(request(command, "avi_sample", avi, 0, index, size), "Coded")
        mov_sample = ok(request(command, "mov_sample", mov, 0, index, size), "Coded")
        assert avi_sample[:2] == [index, 1]
        ticks = 2048 * index
        assert mov_sample[:4] == [ticks, ticks, 2048, True]
        contents = avi[avi_offset:avi_offset+size]
        assert octets(avi_sample[2]) == octets(mov_sample[4]) == contents == mov[mov_offset:mov_offset+size]

        frame = ok(request(command, "avi_frame", avi, 0, index, size, 768), "Pixels")
        assert frame[:5] == [index, 1, 32, 24, 3]
        pixels = octets(frame[5])
        compare_rgb(pixels, reference[index*2304:(index+1)*2304])
        standalone_frame = ok(request(command, "decode", contents, 768), "Pixels")
        assert standalone_frame[:3] == [32, 24, 3] and octets(standalone_frame[3]) == pixels
        if index == 0:
            synthetic(command, contents, pixels)
            assert request(command, "decode", contents[:-1], 768) == refused("Malformed")
    assert request(command, "avi_frame", avi, 0, 0, 1487, 768) == refused("OutputLimit")
    assert request(command, "avi_frame", avi, 0, 0, 1488, 767) == refused("OutputLimit")

    solid = bytes((16, 100, 214)) * 64
    encoded = request(command, "encode", 8, 8, 3, solid, 90)
    assert encoded["tag"] == "Ok", encoded
    raster = ok(request(command, "decode", octets(encoded["values"][0]), 64), "Pixels")
    assert raster[:3] == [8, 8, 3]
    compare_rgb(octets(raster[3]), solid)
    writer_tests(command)


with tempfile.TemporaryDirectory(prefix="stdlib-video-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["avi","avi_writer","mp4"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "video.amber").write_text("""module video layer app;

fn avi_track(input: String, ordinal: Int) -> Result<avi.Track, avi.Error> effects {} {
  return avi.video_track(input, ordinal);
}

fn avi_sample(input: String, ordinal: Int, number: Int, limit: Int) -> Result<avi.Sample, avi.Error> effects {}
  requires limit >= 0;
{
  return avi.video_sample(input, ordinal, number, limit);
}

fn avi_frame(input: String, ordinal: Int, number: Int, byte_limit: Int, pixel_limit: Int) -> Result<avi.Frame, avi.Error> effects {}
  requires byte_limit >= 0 && pixel_limit >= 0;
{
  return avi.video_frame(input, ordinal, number, byte_limit, pixel_limit);
}

fn mov_track(input: String, ordinal: Int) -> Result<mp4.Track, mp4.Error> effects {} {
  return mp4.video_track(input, ordinal);
}

fn mov_sample(input: String, ordinal: Int, number: Int, limit: Int) -> Result<mp4.Sample, mp4.Error> effects {}
  requires limit >= 0;
{
  return mp4.video_sample(input, ordinal, number, limit);
}

fn decode(input: String, limit: Int) -> Result<jpeg.Image, jpeg.DecodeError> effects {}
  requires limit >= 0;
{
  return mjpeg.decode_frame(input, limit);
}

fn encode(width: Int, height: Int, channels: Int, pixels: String, quality: Int) -> Result<String, jpeg.Error> effects {} {
  return mjpeg.encode_frame(width, height, channels, pixels, quality);
}

fn encode_avi(width: Int, height: Int, channels: Int, pixels: String, rate: Int, scale: Int, quality: Int, limit: Int) -> Result<String, avi_writer.Error> effects {}
  requires limit >= 0;
{
  return avi_writer.encode_mjpeg(width, height, channels, pixels, rate, scale, quality, limit);
}
""")
    native = work / ("video.exe" if windows else "video")
    guest = work / "video.wasm"
    cache = work / "proof-cache"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", native)
    invoke([wasmtime, "run", "--dir", ".", component],
           "build", project.as_posix(), "--cache", cache.as_posix(),
           "--aot", "--target", "wasm32-wasip3", "-o", guest.as_posix())
    for command in ([str(native)], [wasmtime, "run", "--dir", ".", str(guest)]):
        verify(command)

print("Amber AVI and QuickTime Motion JPEG reads match independent fixtures, and AVI output preserves frames and index")
