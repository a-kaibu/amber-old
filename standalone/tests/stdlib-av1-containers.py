import json
import os
import struct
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
first_ivf_tick = 1 << 33

application = """module media layer app;

fn open_mp4(data: String, ordinal: Int, limit: Int) -> av1_containers.Open effects {} {
  return av1_containers.open_mp4(data, ordinal, limit);
}

fn open_webm(data: String, ordinal: Int, limit: Int) -> av1_containers.Open effects {} {
  return av1_containers.open_webm(data, ordinal, limit);
}

fn open_ivf(data: String) -> av1_containers.Open effects {} {
  return av1_containers.open_ivf(data);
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


def ivf_fixture(split_hidden=False):
    # Keep every temporal unit intact so hidden references precede the
    # displayed picture in the same packet, just as in MP4 and WebM.
    stream = (fixtures / "av1-video-temporal-reordered.obu").read_bytes()
    units = []
    hidden_end = None
    position = 0
    while position < len(stream):
        first = position
        header = stream[position]
        position += 1 + int(bool(header & 4))
        assert header & 2
        size = 0
        shift = 0
        while True:
            octet = stream[position]
            position += 1
            size |= (octet & 0x7f) << shift
            if octet < 128:
                break
            shift += 7
            assert shift < 56
        position += size
        assert position <= len(stream)
        kind = (header >> 3) & 15
        if kind == 2:
            units.append(first)
        if hidden_end is None and len(units) == 2 and kind == 6:
            hidden_end = position
    assert len(units) == frame_count and units[0] == 0
    if split_hidden:
        assert hidden_end is not None and units[1] < hidden_end < units[2]
        units.insert(2, hidden_end)
    header = struct.pack("<4sHH4sHHIIII", b"DKIF", 0, 32, b"AV01", 128, 96, 25, 1, 0xFFFFFFFF, 0)
    return header + b"".join(
        struct.pack("<IQ", end - first, first_ivf_tick + ordinal) + stream[first:end]
        for ordinal, (first, end) in enumerate(zip(units, units[1:] + [len(stream)], strict=True))
    )


def verify(command, kind, expected, fragmented=False):
    # Each container carries the same AV1 stream, including temporal units
    # with hidden references and later show_existing_frame OBUs.
    open_track = "open_" + kind
    if kind == "ivf":
        data = ivf_fixture()
        container = "Ivf"
        opened = request(command, open_track, data)
        changed = data[:8] + b"VP80" + data[12:]
        assert request(command, open_track, changed) == variant("Failed", "Unsupported")
        assert request(command, open_track, data[:31]) == variant("Failed", variant(container, "Malformed"))
    else:
        suffix = "-fragmented.mp4" if fragmented else "." + kind
        data = (fixtures / ("video-temporal-container" + suffix)).read_bytes()
        container = "IsoMedia" if kind == "mp4" else "Matroska"
        opened = request(command, open_track, data, 0, pixels)
        assert request(command, open_track, data, 1, pixels) == variant("Failed", variant(container, "OutOfRange"))
    assert opened["tag"] == "Ready", opened
    track, cursor = opened["values"]
    assert track["tag"] == container
    fields = track["values"][0]["values"]
    if kind == "ivf":
        assert fields == ["Av1", 128, 96, 1, 25, 0xFFFFFFFF]
        assert request(command, "next", data[:43], cursor, len(data), pixels) == variant(
            "Failed", variant(container, "Malformed"))
    else:
        assert fields[1:4] == ["av01" if kind == "mp4" else "V_AV1", 128, 96]
    payload = b"" if kind == "webm" else data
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
        assert sync == (kind != "ivf" and ordinal == 0)
        if kind == "mp4":
            scale = fields[4]
            step_ticks = scale // 25
            assert scale > 0 and scale % 25 == 0
            assert timing == variant("Ticks", ordinal * step_ticks, ordinal * step_ticks, step_ticks, scale)
            pts = timing["values"][1]
        elif kind == "ivf":
            pts = first_ivf_tick + ordinal
            assert timing == variant("IvfTicks", pts)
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


def verify_hidden_ivf(command, expected):
    # The first coded frame after the visible keyframe is hidden. Giving
    # it its own IVF packet still has to update the reference slots.
    data = ivf_fixture(split_hidden=True)
    opened = request(command, "open_ivf", data)
    assert opened["tag"] == "Ready", opened
    _, cursor = opened["values"]
    for ordinal, order in enumerate((0, None, 1)):
        packet = request(command, "next", data, cursor, len(data), pixels)
        assert packet["tag"] == "Packet", packet["tag"]
        picture, timing, sync, cursor = packet["values"]
        assert not sync and timing == variant("IvfTicks", first_ivf_tick + ordinal)
        if order is None:
            assert picture == "None"
        else:
            image, display = picture["values"][0]["values"]
            assert display == variant("Output", order, True, False, "None")
            assert tuple(map(binary, image["values"][6]["values"])) == expected[order]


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
                "--target", target, "--target", "wasm32-wasip3", "--out-dir", str(products)], timeout=7200)
        native, = products.glob("*.exe") if windows else (p for p in products.iterdir() if p.suffix != ".wasm")
        guest, = products.glob("*.wasm")
        expected = reference()
        for command in ([str(native.resolve())], [wasmtime, "run", "--dir", ".", str(guest.resolve())]):
            for kind in ("mp4", "webm", "ivf"):
                verify(command, kind, expected)
            verify(command, "mp4", expected, fragmented=True)
            verify_hidden_ivf(command, expected)
    print("Amber MP4, WebM and IVF AV1 pictures and timing match independent fixtures")


if __name__ == "__main__":
    main()
