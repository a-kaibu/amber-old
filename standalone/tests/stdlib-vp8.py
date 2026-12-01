import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(arg).resolve()) for arg in sys.argv[1:])
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}
fixtures = Path(__file__).resolve().with_name("vp8-fixtures")


def invoke(command, *arguments, request=None):
    result = subprocess.run([*command, *map(str, arguments)], input=request,
                            capture_output=True, env=environment, timeout=180)
    assert result.returncode == 0, (command, arguments, result.stderr, result.stdout[:300])
    return result.stdout


def request(command, function, data, *args):
    body = json.dumps({"function": f"video.{function}", "args": [{"bytes": data.hex()}, *args]}).encode()
    return json.loads(invoke(command, request=body))


def binary(value):
    return bytes.fromhex(value["bytes"]) if isinstance(value, dict) else value.encode()


def ok(response, tag):
    assert response["tag"] == "Ok", response
    body, = response["values"]
    assert body["tag"] == tag, body
    return body


def refused(error):
    return {"tag": "Err", "values": [error]}


def verify_header(frame, expected):
    fields = frame["values"]
    assert fields[:7] == expected["frame"]
    assert fields[7]["tag"] == "Partitions"
    count, ranges = fields[7]["values"]
    assert count == len(expected["partitions"])
    assert [list(extent) for extent in struct.iter_unpack("<QQ", binary(ranges))] == expected["partitions"]
    assert fields[8]["tag"] == "Header"
    clamp, segment, filters, quantizer, refresh, probabilities, skip, modes = fields[8]["values"]
    assert (clamp, refresh, skip, modes) == (expected["clamp"], expected["refresh"], expected["skip"], expected["modes"])
    if isinstance(segment, dict):
        update_map, absolute, offsets, tree = segment["values"]
        segment = {"tag": segment["tag"], "values": [update_map, absolute, binary(offsets).hex(), binary(tree).hex()]}
    assert segment == expected["segment"]
    simple, level, sharpness, deltas = filters["values"]
    assert {"tag": filters["tag"], "values": [simple, level, sharpness, binary(deltas).hex()]} == expected["filter"]
    assert quantizer["tag"] == "Setup"
    assert [quantizer["values"][0], binary(quantizer["values"][1]).hex()] == expected["quantizer"]
    assert len(binary(probabilities)) == 1056
    assert hashlib.sha256(binary(probabilities)).hexdigest() == expected["probability_hash"]


def verify(command):
    # libvpx: four token-partition counts. libwebp: plain and VP8X/ALPH stills.
    # control.vp8 uses a hand-authored arithmetic interval to exercise signed
    # deltas, segment tree weights, skip probability, and an empty partition.
    for name, expected in json.loads((fixtures / "headers.json").read_text()).items():
        data = (fixtures / name).read_bytes()
        first, size = expected["payload"]
        coded = data[first:first+size]
        try:
            verify_header(ok(request(command, "keyframe", coded), "Frame"), expected)
            if name.endswith(".webp"):
                webp = ok(request(command, "webp", data), "Coded")["values"]
                assert webp[:2] == [first, size] and webp[2]["tag"] == "Frame"
                verify_header(webp[2], expected)
            for index, extent in enumerate(expected["partitions"]):
                assert request(command, "token_range", coded, index) == {
                    "tag": "Some", "values": [{"tag": "Range", "values": extent}]}
            assert request(command, "token_range", coded, len(expected["partitions"])) == "None"
        except AssertionError as error:
            raise AssertionError(name) from error

    coded = (fixtures / "control.vp8").read_bytes()
    end = 10 + (int.from_bytes(coded[:3], "little") >> 5)
    assert request(command, "keyframe", coded[:end-1]) == refused("Malformed")
    short_header = (32 | (coded[0] & 31)).to_bytes(3, "little") + coded[3:]
    assert request(command, "keyframe", short_header) == refused("Malformed")
    assert request(command, "keyframe", coded[:end+8]) == refused("Malformed")
    assert request(command, "keyframe", coded[:end] + b"\xff\xff\xff" + coded[end+3:]) == refused("Malformed")
    assert request(command, "keyframe", coded[:3] + b"\0\0\0" + coded[6:]) == refused("Malformed")
    assert request(command, "keyframe", bytes([coded[0] | 1]) + coded[1:]) == refused("Unsupported")
    assert request(command, "token_range", coded, -1) == "None"

    webp = (fixtures / "alpha.webp").read_bytes()
    assert request(command, "webp", webp[:-1]) == refused("Malformed")
    assert request(command, "webp", webp[:24] + bytes([webp[24] ^ 1]) + webp[25:]) == refused("Malformed")
    assert request(command, "webp", webp[:20] + bytes([webp[20] | 2]) + webp[21:]) == refused("Unsupported")


def verify_blocks(command):
    header_fixtures = json.loads((fixtures / "headers.json").read_text())
    references = json.loads((fixtures / "coefficients.json").read_text())
    for name, expected in references.items():
        container = (fixtures / name).read_bytes()
        if name in header_fixtures:
            first, length = header_fixtures[name]["payload"]
        else:
            first = 44  # IVF header followed by one 12-byte frame header.
            length = int.from_bytes(container[32:36], "little")
        coded = container[first:first + length]
        w, h = (n & 16383 for n in struct.unpack_from("<HH", coded, 6))
        grid = ok(request(command, "blocks", coded, w * h), "Coded")["values"]
        width, height, columns, rows, mode_bytes, coefficient_bytes = grid
        assert [width, height, columns, rows] == [w, h, (w + 15) // 16, (h + 15) // 16], name
        count = columns * rows
        modes, coefficients = binary(mode_bytes), binary(coefficient_bytes)
        assert count == expected["records"]
        assert len(modes) == 20 * count and len(coefficients) == 800 * count
        assert hashlib.sha256(modes).hexdigest() == expected["mode_hash"], name
        assert hashlib.sha256(coefficients).hexdigest() == expected["coefficient_hash"], name
        assert sum(1 for mode in modes[2::20] if mode != 4) == expected["has_y2"]
        assert sum(modes[1::20]) == expected["skipped"]
        assert sum(1 for (coefficient,) in struct.iter_unpack("<h", coefficients) if coefficient) == expected["nonzero"]
        assert request(command, "blocks", coded, w * h - 1) == refused("OutputLimit")

    packed = (fixtures / "parts-1.ivf").read_bytes()[44:]
    w, h, *_, end = header_fixtures["parts-1.ivf"]["frame"]
    short_tokens = packed[:end + 1]
    ok(request(command, "keyframe", short_tokens), "Frame")
    assert request(command, "blocks", short_tokens, w * h) == refused("Malformed")
    first_bit, *_ = header_fixtures["parts-1.ivf"]["modes"]["values"]
    short_end = (first_bit + 7) // 8 + 1
    tag = ((short_end - 10) * 32 + packed[0] % 32).to_bytes(3, "little")
    short_modes = tag + packed[3:short_end] + packed[end:]
    ok(request(command, "keyframe", short_modes), "Frame")
    assert request(command, "blocks", short_modes, w * h) == refused("Malformed")


def verify_pixels(command):
    headers = json.loads((fixtures / "headers.json").read_text())
    # FFmpeg with -skip_loop_filter all/none. Profile 1 changes only Y in simple.ivf.
    # The two *-tokens.ivf streams use level 52, sharpness 5 and the same samples
    # before filtering. The second macroblock's Y2 is either 16 zero tokens or an
    # immediate EOB. Only the coded zero tokens enable its inner-edge filtering.
    for function, manifest in (("image", "unfiltered.json"), ("filtered", "filtered.json")):
        pictures = json.loads((fixtures / manifest).read_text())
        for name, reference in pictures.items():
            file = (fixtures / name).read_bytes()
            if name in headers:
                first, size = headers[name]["payload"]
            else:
                first, size = 44, int.from_bytes(file[32:36], "little")
            coded = file[first:first + size]
            w, h = (word & 16383 for word in struct.unpack_from("<HH", coded, 6))
            width, height, y, u, v = ok(request(command, function, coded, w * h), "Yuv420")["values"]
            assert (width, height) == (w, h), (function, name)
            planes = [binary(value) for value in (y, u, v)]
            chroma = ((w + 1) // 2) * ((h + 1) // 2)
            assert [len(plane) for plane in planes] == [w * h, chroma, chroma], (function, name)
            assert [hashlib.sha256(plane).hexdigest() for plane in planes] == reference["sha256"], (function, name)
            assert request(command, function, coded, w * h - 1) == refused("OutputLimit")

    # Independently computed in natural coefficient order according to RFC 6386 §14.
    zigzag = (0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15)
    for name, vector in json.loads((fixtures / "inverse.json").read_text()).items():
        coded = struct.pack("<16h", *(vector["coefficients"][position] for position in zigzag))
        for walsh, algorithm in ((False, "idct"), (True, "wht")):
            decoded = binary(request(command, "inverse", coded, walsh))
            assert list(struct.unpack("<16h", decoded)) == vector[algorithm], (name, algorithm)


with tempfile.TemporaryDirectory(prefix="stdlib-vp8-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["webp_vp8","vp8_pixels"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
    )
    (project / "video.amber").write_text("""module video layer app;

fn keyframe(data: String) -> Result<vp8.Keyframe, vp8.Error> effects {} {
  return vp8.keyframe(data);
}

fn webp(data: String) -> Result<webp_vp8.Image, vp8.Error> effects {} {
  return webp_vp8.keyframe(data);
}

fn blocks(data: String, limit: Int) -> Result<vp8_blocks.Frame, vp8_blocks.Error> effects {}
  requires limit >= 0;
{
  return vp8_blocks.decode(data, limit);
}

fn image(data: String, limit: Int) -> Result<vp8_pixels.Image, vp8_blocks.Error> effects {}
  requires limit >= 0;
{
  return vp8_pixels.reconstruct(data, limit);
}

fn filtered(data: String, limit: Int) -> Result<vp8_pixels.Image, vp8_blocks.Error> effects {}
  requires limit >= 0;
{
  return vp8_pixels.decode(data, limit);
}

fn inverse(data: String, walsh: Bool) -> String effects {} {
  return if (text.length(data) != 32) { "" } else { vp8_inverse.block(data, 0, 1, 1, false, 0, walsh) };
}

fn token_range(data: String, part: Int) -> Option<vp8.Extent> effects {} {
  return match (vp8.keyframe(data)) {
    Ok(header) => match (header) {
      Frame(width, height, version, hscale, vscale, show, end, parts, entropy) => vp8.token_range(parts, part),
    },
    Err(error) => Option::<vp8.Extent>.None,
  };
}
""")
    native = work / ("video.exe" if windows else "video")
    guest = work / "video.wasm"
    cache = work / "proof-cache"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", native)
    invoke([wasmtime, "run", "--dir", ".", component], "build", project.as_posix(), "--cache", cache.as_posix(),
           "--aot", "--target", "wasm32-wasip3", "-o", guest.as_posix())
    for command in ([str(native)], [wasmtime, "run", "--dir", ".", str(guest)]):
        verify(command)
        verify_blocks(command)
        verify_pixels(command)

print("Amber VP8 keyframe headers, coefficients and YUV planes before and after loop filtering match reference fixtures")
