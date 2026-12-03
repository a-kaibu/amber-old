from pathlib import Path
import hashlib
import json
import os
import struct
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(arg).resolve()) for arg in sys.argv[1:])
fixtures = Path(__file__).resolve().with_name("webm-fixtures")
environment = {**os.environ, "PATH": ""}
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"


def run(command, *args, request=None):
    result = subprocess.run([*command, *map(str, args)], input=request, capture_output=True,
                            env=environment, timeout=240)
    assert result.returncode == 0, (command, args, result.stderr, result.stdout[:300])
    return result.stdout


def value(data):
    return {"bytes": data.hex()}


def binary(data):
    return bytes.fromhex(data["bytes"]) if isinstance(data, dict) else data.encode()


def call(command, name, *args):
    request = json.dumps({"function": f"video.{name}", "args": args}).encode()
    return json.loads(run(command, request=request))


def ok(result, tag):
    assert result["tag"] == "Ok", result
    item, = result["values"]
    assert (item["tag"] if isinstance(item, dict) else item) == tag, tag
    return item


def error(name):
    return {"tag": "Err", "values": [name]}


def variant(tag, *values):
    return {"tag": tag, "values": list(values)}


def frame_hash(image, width, height):
    assert image["tag"] == "Yuv420" and image["values"][:2] == [width, height]
    y, u, v = map(binary, image["values"][2:])
    chroma_size = ((width + 1) // 2) * ((height + 1) // 2)
    assert (len(y), len(u), len(v)) == (width * height, chroma_size, chroma_size)
    return hashlib.sha256(y + u + v).hexdigest()


def exercise_ivf_video(command, manifest):
    source = fixtures.with_name("vp8-fixtures")
    for name, hidden_frame in (("inter-video.ivf", None), ("profile-0.ivf", 1)):
        data = bytearray((source / name).read_bytes())
        width, height, denominator, numerator, declared = struct.unpack_from("<HHIII", data, 12)
        position = 32
        samples = []
        while position < len(data):
            size, stamp = struct.unpack_from("<IQ", data, position)
            if len(samples) == hidden_frame:
                data[position + 12] &= ~16
            next_position = position + 12 + size
            samples.append((size, stamp, next_position))
            position = next_position
        wire = value(data)
        ready = call(command, "open_ivf", wire)
        assert ready["tag"] == "Ready"
        track, cursor = ready["values"]
        assert track == variant("Ivf", variant("Video", "Vp8", width, height, numerator, denominator, declared))
        assert cursor == variant("Reading", variant("Ivf", 32), "Empty")
        limit = width * height
        reference = manifest[name]
        assert len(samples) == len(reference)
        for ordinal, (record, digest) in enumerate(zip(samples, reference, strict=True)):
            size, stamp, next_position = record
            if ordinal < 2:
                assert call(command, "read_vp8", wire, cursor, size - 1, limit) == variant("Failed", variant("Ivf", "OutputLimit"))
                assert call(command, "read_vp8", wire, cursor, size, limit - 1) == variant("Failed", variant("Decode", "OutputLimit"))
            step = call(command, "read_vp8", wire, cursor, size, limit)
            assert step["tag"] == "Frame", (name, ordinal, step.get("tag"))
            show, image, timing, cursor = step["values"]
            assert show is (ordinal != hidden_frame)
            assert timing == variant("Ticks", stamp)
            assert cursor["values"][0] == variant("Ivf", next_position)
            assert frame_hash(image, width, height) == digest, (name, ordinal)
        assert call(command, "read_vp8", wire, cursor, 0, 0) == "End"

        unsupported = data[:8] + b"AV01" + data[12:]
        assert call(command, "open_ivf", value(unsupported)) == variant("Failed", "Unsupported")
        truncated = data[:43]
        assert call(command, "open_ivf", value(truncated[:31])) == variant("Failed", variant("Ivf", "Malformed"))
        initial = ready["values"][1]
        assert call(command, "read_vp8", value(truncated), initial, 32, limit) == variant("Failed", variant("Ivf", "Malformed"))
        assert call(command, "read_vp8", wire, initial, -1, limit) == variant("Failed", "Invalid")
        assert call(command, "read_vp8", wire, initial, 32, -1) == variant("Failed", "Invalid")


def mp4_video(packets, width, height, fragmented):
    def words(*values):
        return struct.pack(f">{len(values)}I", *values)

    def box(kind, payload):
        return words(8 + len(payload)) + kind + payload

    def full(kind, flags, payload):
        return box(kind, words(flags) + payload)

    config = bytes.fromhex("010000000000820202020000")
    sample_entry = bytes(6) + struct.pack(">H", 1) + bytes(16) + struct.pack(">HH", width, height) + bytes(50)
    description = full(b"stsd", 0, words(1) + box(b"vp08", sample_entry + box(b"vpcC", config)))
    sizes = [len(packet) for packet in packets]
    sync_samples = [index for index, packet in enumerate(packets, 1) if not packet[0] & 1]
    duration = 100
    tracks = full(b"tkhd", 3, words(0, 0, 1) + bytes(68))
    clock = full(b"mdhd", 0, words(0, 0, 1000, len(packets) * duration) + bytes(4))
    handler = full(b"hdlr", 0, bytes(4) + b"vide" + bytes(13))
    data_info = box(b"dinf", full(b"dref", 0, words(1) + full(b"url ", 1, b"")))

    def movie(tables, extensions=b""):
        media = box(b"minf", data_info + box(b"stbl", description + tables))
        return box(b"moov", box(b"trak", tracks + box(b"mdia", clock + handler + media)) + extensions)

    media_data = box(b"mdat", b"".join(packets))
    if not fragmented:
        tables = (full(b"stsz", 0, words(0, len(sizes), *sizes))
                  + full(b"stsc", 0, words(1, 1, len(packets), 1))
                  + full(b"stco", 0, words(1, 8))
                  + full(b"stts", 0, words(1, len(packets), duration))
                  + full(b"ctts", 1 << 24, words(1, len(packets), 0xFFFFFFFB))
                  + full(b"stss", 0, words(len(sync_samples), *sync_samples)))
        return media_data + movie(tables), config

    defaults = box(b"mvex", full(b"trex", 0, words(1, 1, duration, 0, 0)))
    init = movie(full(b"stsz", 0, words(0, 0)), defaults)
    sample_fields = b"".join(words(size, 0 if index in sync_samples else 0x10000, 0xFFFFFFFB)
                             for index, size in enumerate(sizes, 1))

    def fragment(offset):
        header = full(b"tfhd", 0x20000, words(1))
        decode_time = full(b"tfdt", 0, words(0))
        run = full(b"trun", (1 << 24) | 0xE01, words(len(packets), offset) + sample_fields)
        return box(b"moof", full(b"mfhd", 0, words(1)) + box(b"traf", header + decode_time + run))

    return init + fragment(len(fragment(0)) + 8) + media_data, config


def exercise_mp4_video(command, references):
    source = (fixtures.with_name("vp8-fixtures") / "inter-video.ivf").read_bytes()
    width, height = struct.unpack_from("<HH", source, 12)
    packets = []
    position = 32
    while position < len(source):
        size, _ = struct.unpack_from("<IQ", source, position)
        packets.append(source[position + 12:position + 12 + size])
        position += 12 + size

    limit = width * height
    for fragmented in (False, True):
        data, config = mp4_video(packets, width, height, fragmented)
        wire = value(data)
        opened = call(command, "open_vp8_mp4", wire, 0)
        assert opened["tag"] == "Ready", opened
        track, cursor = opened["values"]
        assert track == variant("IsoMedia", variant("Video", 1, "vp08", width, height, 1000, len(packets), value(config)))
        assert call(command, "open_vp8_mp4", wire, 1) == variant("Failed", variant("IsoMedia", "OutOfRange"))
        assert call(command, "read_vp8", wire, cursor, len(packets[0]) - 1, limit) == variant("Failed", variant("IsoMedia", "OutputLimit"))
        assert call(command, "read_vp8", wire, cursor, len(packets[0]), limit - 1) == variant("Failed", variant("Decode", "OutputLimit"))
        for index, (packet, digest) in enumerate(zip(packets, references, strict=True)):
            step = call(command, "read_vp8", wire, cursor, len(packet), limit)
            assert step["tag"] == "Frame", (fragmented, index, step)
            shown, image, timing, cursor = step["values"]
            assert shown and frame_hash(image, width, height) == digest
            assert timing == variant("MediaTicks", 100 * index, 100 * index - 5, 100, 1000, not packet[0] & 1)
        assert call(command, "read_vp8", wire, cursor, 0, 0) == "End"
        unsupported = data.replace(b"vp08", b"vp09", 1)
        assert call(command, "open_vp8_mp4", value(unsupported), 0) == variant("Failed", "Unsupported")


def element(id, payload, unknown=False):
    if unknown:
        size = b"\xff"
    else:
        width = next(i for i in range(1, 9) if len(payload) < (1 << (7 * i)) - 1)
        size = (len(payload) | (1 << (7 * width))).to_bytes(width, "big")
    return bytes.fromhex(id) + size + payload


def integer(id, n):
    return element(id, n.to_bytes(max(1, (n.bit_length() + 7) // 8), "big"))


def handwritten(block_flags=128, clock=True, duration=b"\x03"):
    info = element("1549a966", integer("2ad7b1", 1000))
    dimensions = element("e0", integer("b0", 2) + integer("ba", 3))
    entry = (integer("d7", 130) + integer("83", 1) + element("86", b"V_VP8") + dimensions
             + integer("56aa", 200) + integer("23e383", 900))
    tracks = element("1654ae6b", element("ae", entry))
    a = element("a1", bytes.fromhex("4082fffe00") + b"ABC")
    b = element("a1", bytes.fromhex("4082000200") + b"DEF")
    first = element("1f43b675", integer("e7", 7) + element("a0", element("9b", duration) + a)
                    + element("a0", element("fb", b"\xff") + b), unknown=True)
    second = element("1f43b675", (integer("e7", 13) if clock else b"")
                     + element("a3", bytes.fromhex("4082fffd") + bytes([block_flags]) + b"XYZ"), unknown=True)
    return element("1a45dfa3", element("4282", b"webm")) + element("18538067", info + tracks + first + second, unknown=True)


def exercise(command):
    # ffprobe packet timestamps, keyframe flags and SHA256 payloads.
    references = json.loads((fixtures / "references.json").read_text())
    manifest = json.loads((fixtures.parent / "vp8-fixtures" / "playback.json").read_text())
    rendered = manifest["inter-video.ivf"]
    exercise_ivf_video(command, manifest)
    exercise_mp4_video(command, rendered)
    for name, expected in references.items():
        data = value((fixtures / name).read_bytes())
        track = ok(call(command, "track", data, 0), "Video")["values"]
        assert track[:-1] + [binary(track[-1]).hex()] == expected["track"], name
        cursor = ok(call(command, "open", data, 0), "Reading")
        assert call(command, "open", data, 1) == error("OutOfRange")
        assert call(command, "packet", cursor, 0) == error("OutputLimit")
        decoder = "Empty"
        opened = call(command, "open_vp8_webm", data, 0)
        if track[1] == "V_VP8":
            assert opened["tag"] == "Ready"
            wrapped_track, playback = opened["values"]
            exact_track = ok(call(command, "track", data, 0), "Video")
            assert wrapped_track == variant("Matroska", exact_track)
            expect = variant("Failed", variant("Matroska", "OutputLimit"))
            assert call(command, "read_vp8", "", playback, 0, track[2] * track[3]) == expect
            expect = variant("Failed", variant("Decode", "OutputLimit"))
            assert call(command, "read_vp8", "", playback, 1048576, track[2] * track[3] - 1) == expect
        else:
            assert opened == variant("Failed", "Unsupported")
        assert call(command, "open_vp8_webm", data, 1) == variant("Failed", variant("Matroska", "OutOfRange"))
        for index, (stamp, duration, key, sha) in enumerate(expected["packets"]):
            sample, cursor = ok(call(command, "packet", cursor, 1048576), "Packet")["values"]
            assert sample["tag"] == "Coded"
            position, length, sync, payload = sample["values"]
            assert [position, length, sync, hashlib.sha256(binary(payload)).hexdigest()] == [stamp, duration, key, sha]
            if track[1] == "V_VP8":
                shown, image, decoder = ok(call(command, "decode", payload, decoder, track[2] * track[3]), "Decoded")["values"]
                assert image["tag"] == "Yuv420" and shown
                assert image["values"][:2] == track[2:4]
                assert frame_hash(image, track[2], track[3]) == rendered[index]
                played = call(command, "read_vp8", "", playback, 1048576, track[2] * track[3])
                assert played["tag"] == "Frame"
                visible, output, timing, playback = played["values"]
                assert (visible, output, timing) == (shown, image, variant("Nanoseconds", stamp, duration))
        ok(call(command, "packet", cursor, 0), "End")
        if track[1] == "V_VP8":
            assert call(command, "read_vp8", "", playback, 0, 0) == "End"

    for flags, clock in ((128, True), (132, True), (128, False)):
        cursor = ok(call(command, "open", value(handwritten(flags, clock)), 0), "Reading")
        for reference in ((4800, 3000, True, b"ABC"), (8800, 900, False, b"DEF")):
            sample, cursor = ok(call(command, "packet", cursor, 3), "Packet")["values"]
            time, duration, key, payload = sample["values"]
            assert (time, duration, key, binary(payload)) == reference
        result = call(command, "packet", cursor, 3)
        if not clock:
            assert result == error("Malformed")
        elif flags != 128:
            assert result == error("Unsupported")
        else:
            sample, cursor = ok(result, "Packet")["values"]
            assert sample["values"] == [9800, 900, True, "XYZ"]
            ok(call(command, "packet", cursor, 0), "End")
    assert call(command, "open", value(b"\x1a\x45\xdf\xa3\x40"), 0) == error("Malformed")
    cursor = ok(call(command, "open", value(handwritten(duration=bytes(9))), 0), "Reading")
    assert call(command, "packet", cursor, 3) == error("Malformed")


with tempfile.TemporaryDirectory(prefix="stdlib-webm-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["vp8_containers"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "video.amber").write_text("""module video layer app;
fn open_ivf(data: String) -> vp8_containers.Open effects {} {
  return vp8_containers.open_ivf(data);
}
fn open_vp8_mp4(data: String, ordinal: Int) -> vp8_containers.Open effects {} {
  return vp8_containers.open_mp4(data, ordinal);
}
fn open_vp8_webm(data: String, ordinal: Int) -> vp8_containers.Open effects {} {
  return vp8_containers.open_webm(data, ordinal);
}
fn read_vp8(data: String, cursor: vp8_containers.Cursor, byte_limit: Int, pixel_limit: Int) -> vp8_containers.Step effects {} {
  return vp8_containers.read(data, cursor, byte_limit, pixel_limit);
}


fn open(data: String, ordinal: Int) -> Result<webm.Cursor, webm_track.Error> effects {} {
  return webm.open(data, ordinal);
}
fn track(data: String, ordinal: Int) -> Result<webm_track.Track, webm_track.Error> effects {} {
  return webm.video_track(data, ordinal);
}
fn packet(cursor: webm.Cursor, limit: Int) -> Result<webm.Step, webm_track.Error> effects {}
  requires limit >= 0;
{
  return webm.next(cursor, limit);
}
fn decode(data: String, decoder: vp8_video.Decoder, limit: Int) -> Result<vp8_video.Step, vp8_blocks.Error> effects {}
  requires limit >= 0;
{
  return vp8_video.decode(data, decoder, limit);
}
""")
    native = work / ("video.exe" if windows else "video")
    guest = work / "video.wasm"
    cache = work / "proof-cache"
    run([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", native)
    run([wasmtime, "run", "--dir", ".", component], "build", project.as_posix(), "--cache", cache.as_posix(),
        "--aot", "--target", "wasm32-wasip3", "-o", guest.as_posix())
    exercise([str(native)])
    exercise([wasmtime, "run", "--dir", ".", str(guest)])

print("Amber VP8 playback, IVF ticks and WebM packet timestamps, payloads and pixels match reference fixtures")
