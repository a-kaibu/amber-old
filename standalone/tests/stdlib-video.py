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


def variant(tag, *values):
    return {"tag": tag, "values": list(values)}


def octets(value):
    return bytes.fromhex(value["bytes"]) if isinstance(value, dict) else value.encode()


def result_bytes(result):
    assert result["tag"] == "Ok", result
    value, = result["values"]
    return octets(value)


def ivf_tests(command):
    data = (fixtures.with_name("vp8-fixtures") / "inter-video.ivf").read_bytes()
    signature, version, length, tag, width, height, denominator, numerator, count, reserved = struct.unpack_from(
        "<4sHH4sHHIIII", data)
    assert (signature, version, length, tag, reserved) == (b"DKIF", 0, 32, b"VP80", 0)
    fields = ["Vp8", width, height, numerator, denominator, count]
    assert ok(request(command, "ivf_open", data), "Video") == fields
    header = {"tag": "Video", "values": fields}
    assert result_bytes(request(command, "ivf_header", header)) == data[:32]
    position = 32
    frames = 0
    while position < len(data):
        size, timestamp = struct.unpack_from("<IQ", data, position)
        following = position + 12 + size
        payload = data[position + 12:following]
        assert request(command, "ivf_read", data, position, size - 1) == refused("OutputLimit")
        ticks, compressed, next_offset = ok(request(command, "ivf_read", data, position, size), "Frame")
        assert (ticks, octets(compressed), next_offset) == (timestamp, payload, following)
        assert result_bytes(request(command, "ivf_packet", ticks, payload)) == data[position:following]
        position = next_offset
        frames += 1
    assert frames >= 2 and position == len(data)
    assert request(command, "ivf_read", data, position, 0) == {"tag": "Ok", "values": ["End"]}

    for name, tag in (("Vp8", b"VP80"), ("Vp9", b"VP90"), ("Av1", b"AV01")):
        fields = [name, 65535, 1, 1001, 30000, 0xFFFFFFFF]
        meta = {"tag": "Video", "values": fields}
        fixed = struct.pack("<4sHH4sHHIIII", b"DKIF", 0, 32, tag, 65535, 1, 30000, 1001, 0xFFFFFFFF, 0)
        assert result_bytes(request(command, "ivf_header", meta)) == fixed
        assert ok(request(command, "ivf_open", fixed), "Video") == fields
        # A count is advisory. Tick values are the raw unsigned 64-bit values.
        timestamp = 0xFEDCBA9876543210
        payload = b"\0\x80last\xff"
        packet = struct.pack("<IQ", len(payload), timestamp) + payload
        arbitrary = fixed + packet
        assert result_bytes(request(command, "ivf_packet", timestamp, payload)) == packet
        ticks, compressed, end = ok(request(command, "ivf_read", arbitrary, 32, len(payload)), "Frame")
        assert (ticks, octets(compressed), end) == (timestamp, payload, len(arbitrary))
        for partial in (arbitrary[:33], arbitrary[:43], arbitrary[:-1]):
            assert request(command, "ivf_read", partial, 32, len(payload)) == refused("Malformed")

    for bad in (data[:31], b"RIFF" + data[4:], data[:12] + b"\0\0" + data[14:],
                data[:20] + bytes(4) + data[24:]):
        assert request(command, "ivf_open", bad) == refused("Malformed")
    for bad in (data[:4] + b"\x01\0" + data[6:], data[:6] + b"\x21\0" + data[8:],
                data[:8] + b"XVID" + data[12:]):
        assert request(command, "ivf_open", bad) == refused("Unsupported")
    for position, limit in ((-1, 16), (31, 16), (len(data) + 1, 16), (32, -1)):
        assert request(command, "ivf_read", data, position, limit) == refused("Malformed")
    assert request(command, "ivf_read", data[:32] + bytes(12), 32, 16) == refused("Malformed")
    for ticks, payload in ((-1, b"x"), (1 << 64, b"x"), (0, b"")):
        assert request(command, "ivf_packet", ticks, payload) == refused("Malformed")
    for sequence in (["Vp8", 0, 8, 1, 24, 1], ["Vp8", 8, 65536, 1, 24, 1],
                     ["Vp8", 8, 8, 1, 0, 1], ["Vp8", 8, 8, 1, 24, 1 << 32]):
        assert request(command, "ivf_header", {"tag": "Video", "values": sequence}) == refused("Malformed")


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
    opened = variant("Avi", *ok(request(command, "open_avi", data, 0), "Avi"))
    assert ok(request(command, "mjpeg_sample", data, opened, 1, 0, 0), "Dropped") == [
        variant("AviTicks", 3003, 1001, 30000),
    ]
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
    assert request(command, "open_avi", wrong_codec, 0) == refused("Unsupported")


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
    fragmented = (fixtures / "mjpeg-fragmented.mov").read_bytes()
    reference = (fixtures / "mjpeg.rgb").read_bytes()
    avi_track = variant("Video", 1, "MJPG", 32, 24, 5, 1, 0, 3)
    mov_track = variant("Video", 1, "jpeg", 32, 24, 10240, 3, "")
    assert ok(request(command, "avi_track", avi, 0), "Video") == avi_track["values"]
    assert ok(request(command, "mov_track", mov, 0), "Video") == mov_track["values"]
    avi_opened = variant("Avi", 0, avi_track)
    mov_opened = variant("IsoMedia", 0, mov_track)
    assert request(command, "open_avi", avi, 0) == variant("Ok", avi_opened)
    for data in (mov, fragmented):
        assert request(command, "open_mp4", data, 0) == variant("Ok", mov_opened)
        assert request(command, "mjpeg_sample", data, mov_opened, 0, 1487, 768) == refused(variant("IsoMedia", "OutputLimit"))
        assert request(command, "mjpeg_sample", data, mov_opened, 0, 1488, 767) == refused(variant("Decode", "OutputLimit"))
        assert request(command, "mjpeg_sample", data, mov_opened, 3, 4096, 768) == refused(variant("IsoMedia", "OutOfRange"))
    assert request(command, "avi_track", avi, 1) == refused("OutOfRange")
    assert request(command, "open_avi", avi, 1) == refused(variant("Avi", "OutOfRange"))
    assert request(command, "mjpeg_sample", avi, avi_opened, 0, -1, 768) == refused("Invalid")
    assert request(command, "mjpeg_sample", avi, avi_opened, 0, 1487, 768) == refused(variant("Avi", "OutputLimit"))
    assert request(command, "mjpeg_sample", avi, avi_opened, 0, 1488, 767) == refused(variant("Decode", "OutputLimit"))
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
        image = variant("Pixels", *standalone_frame)
        avi_timing = variant("AviTicks", index, 1, 5)
        assert ok(request(command, "mjpeg_sample", avi, avi_opened, index, size, 768), "Frame") == [image, avi_timing]
        mov_timing = variant("MediaTicks", ticks, ticks, 2048, 10240, True)
        for data in (mov, fragmented):
            assert ok(request(command, "mjpeg_sample", data, mov_opened, index, size, 768), "Frame") == [image, mov_timing]
        if index == 0:
            synthetic(command, contents, pixels)
            assert request(command, "decode", contents[:-1], 768) == refused("Malformed")
    assert request(command, "avi_frame", avi, 0, 0, 1487, 768) == refused("OutputLimit")
    assert request(command, "avi_frame", avi, 0, 0, 1488, 767) == refused("OutputLimit")
    stsd = mov.index(b"stsd")
    width_offset = stsd + 44
    assert mov[width_offset:width_offset+4] == struct.pack(">HH", 32, 24)
    wrong_size = mov[:width_offset] + struct.pack(">H", 31) + mov[width_offset+2:]
    wrong_track = variant("IsoMedia", *ok(request(command, "open_mp4", wrong_size, 0), "IsoMedia"))
    assert request(command, "mjpeg_sample", wrong_size, wrong_track, 0, 1488, 768) == refused("Dimensions")
    avc = (fixtures.with_name("bmff-fixtures") / "avc-aac.mp4").read_bytes()
    assert request(command, "open_mp4", avc, 0) == refused("Unsupported")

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
        '{"stdlib":["avi_writer","ivf","mjpeg_containers"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "video.amber").write_text("""module video layer app;

fn ivf_open(input: String) -> Result<ivf.Info, ivf.Error> effects {} {
  return ivf.open(input);
}

fn ivf_read(input: String, position: Int, limit: Int) -> Result<ivf.Step, ivf.Error> effects {} {
  return ivf.read(input, position, limit);
}

fn ivf_header(info: ivf.Info) -> Result<String, ivf.Error> effects {} {
  return ivf.write_header(info);
}

fn ivf_packet(timestamp: Int, input: String) -> Result<String, ivf.Error> effects {} {
  return ivf.write_packet(timestamp, input);
}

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

fn open_avi(input: String, ordinal: Int) -> Result<mjpeg_containers.Track, mjpeg_containers.Error> effects {} {
  return mjpeg_containers.open_avi(input, ordinal);
}

fn open_mp4(input: String, ordinal: Int) -> Result<mjpeg_containers.Track, mjpeg_containers.Error> effects {} {
  return mjpeg_containers.open_mp4(input, ordinal);
}

fn mjpeg_sample(input: String, track: mjpeg_containers.Track, number: Int, byte_limit: Int, pixel_limit: Int) -> Result<mjpeg_containers.Sample, mjpeg_containers.Error> effects {} {
  return mjpeg_containers.read(input, track, number, byte_limit, pixel_limit);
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
        ivf_tests(command)

print("Amber AVI and QuickTime frames match independent fixtures across flat and fragmented containers, and AVI and IVF writes round-trip")
