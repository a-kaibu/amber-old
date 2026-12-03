import hashlib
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


with tempfile.TemporaryDirectory(prefix="video-nal-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["mp4","video_nal"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}',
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
""", encoding="utf-8")
    native = work / ("media.exe" if windows else "media")
    guest = work / "media.wasm"
    cache = work / "proofs"
    invoke([amber], "build", "--aot", "--target", target, project, "--cache", cache, "-o", native)
    invoke([wasmtime, "run", "--dir", ".", component], "build", "--aot", "--target", "wasm32-wasip3",
           project.as_posix(), "--cache", cache.as_posix(), "-o", guest.as_posix())
    exercise([str(native)])
    exercise([wasmtime, "run", guest.as_posix()])

print("AVC and HEVC Annex B output agrees with FFmpeg on native and WASI Preview 3")
