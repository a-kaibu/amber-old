import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import zlib


fixtures = Path(__file__).resolve().with_name("bmff-fixtures")
environment = {**os.environ, "PATH": ""}
pixels = 128 * 96
frame_count = 24
repeated = {2, 4, 6, 8, 10, 12, 14, 16, 19, 21}

application = """module media layer app;

fn open_mp4(data: String, ordinal: Int, limit: Int) -> av1_containers.Open effects {} {
  return av1_containers.open_mp4(data, ordinal, limit);
}

fn open_webm(data: String, ordinal: Int, limit: Int) -> av1_containers.Open effects {} {
  return av1_containers.open_webm(data, ordinal, limit);
}

fn next(data: String, cursor: av1_containers.Cursor, byte_limit: Int, pixel_limit: Int) -> av1_containers.Step effects {} {
  return av1_containers.read(data, cursor, byte_limit, pixel_limit);
}
"""


def invoke(command, data=None, timeout=360):
    outcome = subprocess.run(command, input=data, env=environment, capture_output=True, timeout=timeout)
    assert outcome.returncode == 0, (command, outcome.returncode, outcome.stderr, outcome.stdout[:300])
    return outcome.stdout


def variant(tag, *values):
    return {"tag": tag, "values": list(values)}


def request(command, function, data, *args):
    body = {"function": "media." + function, "args": [{"bytes": data.hex()}, *args]}
    return json.loads(invoke(command, json.dumps(body).encode()))


def binary(value):
    return bytes.fromhex(value["bytes"]) if isinstance(value, dict) else value.encode()


def samples16(data):
    packed = bytearray(2 * len(data))
    packed[::2] = data
    return bytes(packed)


def reference():
    raw = zlib.decompress((fixtures / "av1-video-temporal-reordered.z").read_bytes())
    stride = pixels + pixels // 2
    assert len(raw) == stride * frame_count
    return [
        tuple(map(samples16, (raw[pos:pos + pixels], raw[pos + pixels:pos + pixels + pixels // 4],
                              raw[pos + pixels + pixels // 4:pos + stride])))
        for pos in range(0, len(raw), stride)
    ]


def verify(command, kind, expected, fragmented=False):
    # All three containers remux the same AV1 stream. Temporal units include
    # hidden references and later show_existing_frame OBUs.
    suffix = "-fragmented.mp4" if fragmented else "." + kind
    data = (fixtures / ("video-temporal-container" + suffix)).read_bytes()
    open_track = "open_" + kind
    container = "IsoMedia" if kind == "mp4" else "Matroska"
    opened = request(command, open_track, data, 0, pixels)
    assert opened["tag"] == "Ready", opened
    track, cursor = opened["values"]
    assert track["tag"] == container
    fields = track["values"][0]["values"]
    assert fields[1:4] == ["av01" if kind == "mp4" else "V_AV1", 128, 96]
    assert request(command, open_track, data, 1, pixels) == variant("Failed", variant(container, "OutOfRange"))
    payload = data if kind == "mp4" else b""
    assert request(command, "next", payload, cursor, 1, pixels) == variant("Failed", variant(container, "OutputLimit"))
    assert request(command, "next", payload, cursor, len(data), pixels - 1) == variant(
        "Failed", variant("Decode", variant("Decoder", "OutputLimit"))
    )

    frames = []
    for ordinal in range(frame_count + 1):
        step = request(command, "next", payload, cursor, len(data), pixels)
        if step == "End":
            assert ordinal == frame_count
            break
        assert step["tag"] == "Packet" and ordinal < frame_count, (kind, ordinal)
        picture, timing, sync, cursor = step["values"]
        assert sync == (ordinal == 0)
        if kind == "mp4":
            scale = fields[4]
            step_ticks = scale // 25
            assert scale > 0 and scale % 25 == 0
            assert timing == variant("Ticks", ordinal * step_ticks, ordinal * step_ticks, step_ticks, scale)
            pts = timing["values"][1]
        else:
            assert timing == variant("Nanoseconds", ordinal * 40_000_000, 40_000_000)
            pts = timing["values"][0]
        assert picture["tag"] == "Some"
        output, = picture["values"]
        assert output["tag"] == "Output"
        image, display = output["values"]
        assert image["tag"] == "Raster" and image["values"][:6] == [128, 96, 8, False, True, True]
        order = display["values"][0]
        assert display == variant("Output", order, True, order in repeated, "None")
        frames.append((pts, order, tuple(map(binary, image["values"][6]["values"]))))
    assert [(order, planes) for _, order, planes in sorted(frames)] == list(enumerate(expected))


def main():
    amber, wasmtime = (str(Path(arg).resolve()) for arg in sys.argv[1:])
    windows = sys.platform == "win32"
    target = "x86_64-windows" if windows else "x86_64-linux"
    with tempfile.TemporaryDirectory(prefix="stdlib-av1-containers-", dir="build") as scratch:
        work = Path(scratch)
        project = work / "project"
        project.mkdir()
        (project / "policy.json").write_text(
            '{"stdlib":["av1_containers"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}',
            encoding="utf-8",
        )
        (project / "media.amber").write_text(application, encoding="utf-8")
        products = work / "products"
        invoke([amber, "build", str(project), "--cache", str(work / "proof-cache"), "--aot",
                "--target", target, "--target", "wasm32-wasip3", "--out-dir", str(products)], timeout=3600)
        native, = products.glob("*.exe") if windows else (p for p in products.iterdir() if p.suffix != ".wasm")
        guest, = products.glob("*.wasm")
        expected = reference()
        for command in ([str(native.resolve())], [wasmtime, "run", "--dir", ".", str(guest.resolve())]):
            for kind in ("mp4", "webm"):
                verify(command, kind, expected)
            verify(command, "mp4", expected, fragmented=True)
    print("Amber MP4 and WebM AV1 pictures and timing match independent fixtures")


if __name__ == "__main__":
    main()
