import hashlib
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
fixtures = Path(__file__).with_name("bmff-fixtures")


def invoke(host, *arguments, request=None):
    process = subprocess.run(
        [*host, *map(str, arguments)], input=request, env=environment, capture_output=True, timeout=600
    )
    assert process.returncode == 0, (host, arguments, process.stderr, process.stdout[:300])
    return process.stdout


def call(host, function, data, *arguments):
    request = json.dumps({"function": f"media.{function}", "args": [{"bytes": data.hex()}, *arguments]})
    return json.loads(invoke(host, request=request.encode()))


def ok(result):
    assert result["tag"] == "Ok", result
    return result["values"][0]


def error(name):
    return {"tag": "Err", "values": [name]}


def binary(value):
    return value.encode() if isinstance(value, str) else bytes.fromhex(value["bytes"])


def verify_fixture(host, filename, codec, size, digest, packets):
    data = (fixtures / filename).read_bytes()
    track = ok(call(host, "track", data))["values"]
    assert track[1] == codec
    configuration = binary(track[6])
    annex_b = ok(call(host, "headers", configuration, codec, size))
    assert annex_b["tag"] == "AnnexB", annex_b
    width, headers = annex_b["values"]
    assert width == 4
    assert len(binary(headers)) == size
    assert hashlib.sha256(binary(headers)).hexdigest() == digest
    assert call(host, "headers", configuration, codec, size - 1) == error("OutputLimit")
    assert call(host, "headers", configuration[:-1], codec, size) == error("Malformed")

    for index, (byte_count, expected) in enumerate(packets):
        sample = ok(call(host, "sample", data, index, byte_count))["values"]
        coded = binary(sample[4])
        annex_b = binary(ok(call(host, "packet", coded, codec, width, byte_count)))
        assert len(annex_b) == byte_count
        assert hashlib.sha256(annex_b).hexdigest() == expected
        assert call(host, "packet", coded, codec, width, byte_count - 1) == error("OutputLimit")
        assert call(host, "packet", coded[:-1], codec, width, byte_count) == error("Malformed")


def exercise(host):
    # FFmpeg h264_mp4toannexb and hevc_mp4toannexb, with four-byte start codes.
    # HEVC fixture is FFmpeg/libx265 testsrc2 32x32 at 2 fps with encoder-info SEI disabled.
    verify_fixture(host, "avc-aac.mp4", "avc1", 39,
                   "bfebb6a237d3665ba79966ecbb311b40afa1d0f360ac949cb08a77582982efce",
                   [(1359, "c3869d5075c408b51f0fca7324600587f810fae6e806810d0ed15d2db2026b9f")])
    verify_fixture(host, "hevc-small.mp4", "hvc1", 83,
                   "e18264e0d9a23218c7f523b8e8d9fbdfb956816b8ac784bd94d09e1626df2fc2",
                   [(477, "befce685336b89666070580eb3ebb069b0b6374a37f1d1e70a559a317599544a"),
                    (105, "203a5a8dcea6df5193b1060e5f654508837064736c1ac3f714ab049d0347b3a9")])
    assert binary(ok(call(host, "packet", b"\x02\x65a\x02\x41b", "avc3", 1, 12))) == b"\0\0\0\1\x65a\0\0\0\1\x41b"
    assert binary(ok(call(host, "packet", b"\0\x02\x02\x01", "hev1", 2, 6))) == b"\0\0\0\1\x02\x01"
    for payload in (b"", b"\0", b"\x01", b"\x01\xff", b"\x01\x00"):
        assert call(host, "packet", payload, "avc1", 1, 100) == error("Malformed")
    assert call(host, "packet", b"\x02\x02\x00", "hvc1", 1, 100) == error("Malformed")
    assert call(host, "packet", b"\x01\x65", "avc1", 3, 100) == error("Unsupported")
    assert call(host, "headers", b"\x01", "vp09", 100) == error("Unsupported")
    assert call(host, "headers", b"\x02", "hvc1", 100) == error("Unsupported")


def vp9_exercise(host):
    # FFmpeg/libvpx-vp9, 64x48 at 15 fps. The IVF fixture retains the first two packets.
    ivf = (fixtures / "vp9-small.ivf").read_bytes()
    first_length, _ = struct.unpack_from("<IQ", ivf, 32)
    second_header = 44 + first_length
    second_length, _ = struct.unpack_from("<IQ", ivf, second_header)
    first = ivf[44:second_header]
    second = ivf[second_header + 12:]
    assert len(second) == second_length
    assert ok(call(host, "vp9_prefix", second))["values"] == [0, False, True, False, False, 8]
    assert ok(call(host, "vp9_prefix", b"\x8b")) == {"tag": "Existing", "values": [0, 3]}
    # Profile 1, 2 and 3 prefixes from libvpx lossless 42x30 keyframes.
    for profile, width, height, depth, source in [
        (0, 64, 48, 8, first),
        (1, 42, 30, 8, bytes.fromhex("a2498342000052003ac00704")),
        (2, 42, 30, 10, bytes.fromhex("9249834200014800eb001c12")),
        (3, 42, 30, 12, bytes.fromhex("b124c1a1400014800eb001c1")),
    ]:
        prefix = ok(call(host, "vp9_prefix", source))
        assert prefix["tag"] == "Coded" and prefix["values"][:5] == [profile, True, True, False, False]
        picture = ok(call(host, "vp9_key", source))
        assert picture["tag"] == "Picture"
        assert picture["values"][:4] == [width, height, width, height]
        assert picture["values"][4] == {"tag": "Format", "values": [depth, 0, False, profile % 2 == 0, profile % 2 == 0]}
        required = (picture["values"][5] + 7) // 8
        assert call(host, "vp9_key", source[:required - 1]) == error("Malformed")
    assert call(host, "vp9_key", b"\x8b") == error("Unsupported")

    for width, frames in [(1, [bytes([0x88 + slot]) for slot in range(8)]), (2, [first, second]),
                          (3, [first, second]), (4, [first, second])]:
        marker = bytes([0xc0 + 8 * (width - 1) + len(frames) - 1])
        sizes = b"".join(len(frame).to_bytes(width, "little") for frame in frames)
        content = b"".join(frames)
        packet = content + marker + sizes + marker
        start = 0
        for index, frame in enumerate(frames):
            end = start + len(frame)
            parsed = ok(call(host, "vp9_frame", packet, index, len(frame)))
            assert parsed["tag"] == "Coded" and parsed["values"][:2] == [start, end]
            assert binary(parsed["values"][2]) == frame
            assert call(host, "vp9_frame", packet, index, len(frame) - 1) == error("OutputLimit")
            start = end
        assert call(host, "vp9_frame", packet, len(frames), len(content)) == error("OutOfRange")
        bad = content + marker + bytes(width) + sizes[width:] + marker
        assert call(host, "vp9_frame", bad, 0, len(content)) == error("Malformed")

    # A candidate marker without a matching leading index marker is single-frame data.
    unmatched = b"\x88\x00\xc0"
    assert binary(ok(call(host, "vp9_frame", unmatched, 0, len(unmatched)))["values"][2]) == unmatched


def vp9_partitions(host):
    # FFmpeg trace_headers on the libvpx keyframes. The second uses smptebars,
    # --tile-columns=1 and variance-based adaptive quantization.
    for name, width, height, level, base_q, partitions in [
        ("vp9-small.ivf", 64, 48, 2, 33, [0, 0, 18, 67]),
        ("vp9-segmented-tiles.ivf", 512, 128, 3, 29, [1, 0, 33, 85]),
    ]:
        ivf = (fixtures / name).read_bytes()
        size, _ = struct.unpack_from("<IQ", ivf, 32)
        payload = ivf[44:44 + size]
        layout = ok(call(host, "vp9_layout", payload))
        assert layout["tag"] == "Key"
        picture, filter_settings, quantizer, segments, _, _, _, coded = layout["values"]
        assert picture["values"][:4] == [width, height, width, height]
        assert filter_settings["values"][:3] == [level, 0, True]
        assert struct.unpack("<6H", binary(filter_settings["values"][3])) == (32769, 32768, 32767, 32767, 32768, 32768)
        assert quantizer["values"][0] == base_q
        assert coded == {"tag": "Coded", "values": partitions}
        if width == 64:
            assert segments == "Disabled"
        else:
            probabilities, prediction, absolute, features = segments["values"]
            assert struct.unpack("<7H", binary(probabilities)) == tuple(32768 + p for p in (139, 214, 255, 208, 134, 255, 128))
            assert binary(prediction) == b"\xff\x80" * 3
            expected = [65535] * 32
            for segment, value in [(0, -21), (1, -18), (2, -12), (4, 13)]:
                expected[4 * segment] = 32768 + value
            assert not absolute and struct.unpack("<32H", binary(features)) == tuple(expected)

        cols, rows, compressed_start, tiles_start = partitions
        assert call(host, "vp9_layout", payload[:tiles_start]) == error("Malformed")
        mode = call(host, "vp9_mode", payload, compressed_start, tiles_start, quantizer["values"][-1])
        assert mode["tag"] == "Value" and 0 <= mode["values"][0] <= 4
        count = 1 << (cols + rows)
        position = tiles_start
        for ordinal in range(count):
            if ordinal + 1 < count:
                length = struct.unpack_from(">I", payload, position)[0]
                position += 4
            else:
                length = len(payload) - position
            tile = ok(call(host, "vp9_tile", payload, coded, ordinal, length))
            assert tile["tag"] == "Bytes" and tile["values"][:2] == [position, position + length]
            assert binary(tile["values"][2]) == payload[position:position + length]
            assert call(host, "vp9_tile", payload, coded, ordinal, length - 1) == error("OutputLimit")
            position += length
        assert position == len(payload)
        assert call(host, "vp9_tile", payload, coded, count, len(payload)) == error("OutOfRange")
        if count > 1:
            broken = payload[:tiles_start] + b"\xff" * 4 + payload[tiles_start + 4:]
            assert call(host, "vp9_tile", broken, coded, 0, len(payload)) == error("Malformed")
    assert call(host, "vp9_mode", b"\x80\0", 0, 2, False) == "Invalid"
    assert call(host, "vp9_padding", b"\0\0", 2)
    assert not call(host, "vp9_padding", b"\0\x01", 2)


with tempfile.TemporaryDirectory(prefix="video-nal-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["mp4","video_nal","vp9_packet","vp9_frame","vp9_entropy"],'
        '"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}',
        encoding="utf-8",
    )
    (project / "media.amber").write_text("""module media layer app;

fn track(data: String) -> Result<mp4.Track, mp4.Error> effects {} {
  return mp4.video_track(data, 0);
}

fn sample(data: String, index: Int, limit: Int) -> Result<mp4.Sample, mp4.Error> effects {}
  requires limit >= 0;
{
  return mp4.video_sample(data, 0, index, limit);
}

fn headers(data: String, tag: String, limit: Int) -> Result<video_nal.Configuration, video_nal.Error> effects {} {
  return match (video_nal.codec(tag)) {
    Some(codec) => video_nal.configuration(codec, data, limit),
    None => Result::<video_nal.Configuration, video_nal.Error>.Err(video_nal.Error.Unsupported),
  };
}

fn packet(data: String, tag: String, width: Int, limit: Int) -> Result<String, video_nal.Error> effects {} {
  return match (video_nal.codec(tag)) {
    Some(codec) => video_nal.convert(codec, data, width, limit),
    None => Result::<String, video_nal.Error>.Err(video_nal.Error.Unsupported),
  };
}

fn vp9_prefix(data: String) -> Result<vp9_header.Header, vp9_header.Error> effects {} {
  return vp9_header.prefix(data);
}

fn vp9_key(data: String) -> Result<vp9_header.Key, vp9_header.Error> effects {} {
  return vp9_header.key(data);
}

fn vp9_frame(data: String, index: Int, limit: Int) -> Result<vp9_packet.Frame, vp9_packet.Error> effects {} {
  return match (vp9_packet.open(data)) {
    Ok(packet) => vp9_packet.frame(data, packet, index, limit),
    Err(error) => Result::<vp9_packet.Frame, vp9_packet.Error>.Err(error),
  };
}

fn vp9_layout(data: String) -> Result<vp9_frame.Layout, vp9_frame.Error> effects {} {
  return vp9_frame.open_key(data);
}

fn vp9_tile(data: String, partitions: vp9_frame.Partitions, index: Int, limit: Int) -> Result<vp9_frame.Tile, vp9_frame.Error> effects {} {
  return vp9_frame.tile(data, partitions, index, limit);
}

fn vp9_mode(data: String, start: Int, end: Int, lossless: Bool) -> vp8_bool.Read effects {} {
  return vp9_entropy.transform_mode(data, end, vp9_entropy.begin(data, start, end), lossless);
}

fn vp9_padding(data: String, end: Int) -> Bool effects {} {
  return vp9_entropy.finish(data, end, vp9_entropy.begin(data, 0, end));
}
""", encoding="utf-8")
    native = work / ("media.exe" if windows else "media")
    guest = work / "media.wasm"
    cache = work / "proofs"
    invoke([amber], "build", "--aot", "--target", target, project, "--cache", cache, "-o", native)
    invoke([wasmtime, "run", "--dir", ".", component], "build", "--aot", "--target", "wasm32-wasip3",
           project.as_posix(), "--cache", cache.as_posix(), "-o", guest.as_posix())
    for host in ([str(native)], [wasmtime, "run", guest.as_posix()]):
        exercise(host)
        vp9_exercise(host)
        vp9_partitions(host)

print("AVC and HEVC Annex B output and VP9 packet parsing agree with external fixtures on native and WASI Preview 3")
