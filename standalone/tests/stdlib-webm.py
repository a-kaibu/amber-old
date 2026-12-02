from pathlib import Path
import hashlib
import json
import os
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
    rendered = json.loads((fixtures.parent / "vp8-fixtures" / "playback.json").read_text())["inter-video.ivf"]
    for name, expected in references.items():
        data = value((fixtures / name).read_bytes())
        track = ok(call(command, "track", data, 0), "Video")["values"]
        assert track[:-1] + [binary(track[-1]).hex()] == expected["track"], name
        cursor = ok(call(command, "open", data, 0), "Reading")
        assert call(command, "open", data, 1) == error("OutOfRange")
        assert call(command, "packet", cursor, 0) == error("OutputLimit")
        decoder = "Empty"
        for index, (stamp, duration, key, sha) in enumerate(expected["packets"]):
            sample, cursor = ok(call(command, "packet", cursor, 1048576), "Packet")["values"]
            assert sample["tag"] == "Coded"
            position, length, sync, payload = sample["values"]
            assert [position, length, sync, hashlib.sha256(binary(payload)).hexdigest()] == [stamp, duration, key, sha]
            if track[1] == "V_VP8":
                shown, image, decoder = ok(call(command, "decode", payload, decoder, track[2] * track[3]), "Decoded")["values"]
                assert image["tag"] == "Yuv420" and shown
                assert image["values"][:2] == track[2:4]
                assert hashlib.sha256(b"".join(map(binary, image["values"][2:]))).hexdigest() == rendered[index]
        ok(call(command, "packet", cursor, 0), "End")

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
        '{"stdlib":["webm","vp8_video"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "video.amber").write_text("""module video layer app;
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

print("Amber WebM track, packet time, payload and decoded VP8 pixels match reference fixtures")
