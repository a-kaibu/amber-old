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


def table_values(table):
    assert table["tag"] == "Tables"
    coefficients, luma, chroma, motion = map(binary, table["values"])
    assert (len(coefficients), len(luma), len(chroma), len(motion)) == (1056, 4, 3, 38)
    return [hashlib.sha256(coefficients).hexdigest(), luma.hex(), chroma.hex(), motion.hex()]


def context_values(context):
    assert context["tag"] == "Saved"
    memory, table = context["values"]
    assert memory["tag"] == "Stored"
    absolute, offsets, deltas = memory["values"]
    return [absolute, binary(offsets).hex(), binary(deltas).hex(), *table_values(table)]


def inter_values(frame):
    version, show, end, tokens, settings, references, modes, following, reader = frame["values"]
    assert tokens["tag"] == "Partitions" and settings["tag"] == "Settings" and modes["tag"] == "Probabilities"
    count, encoded = tokens["values"]
    ranges = [list(pair) for pair in struct.iter_unpack("<QQ", binary(encoded))]
    assert count == len(ranges)
    segment, filtering, quantizer = settings["values"]
    if isinstance(segment, dict):
        update_map, absolute, offsets, weights = segment["values"]
        segment = {"tag": segment["tag"], "values": [update_map, absolute, binary(offsets).hex(), binary(weights).hex()]}
    simple, level, sharpness, deltas = filtering["values"]
    base, quantizer_adjustments = quantizer["values"]
    return {"tag": [version, show, end], "parts": ranges, "refs": references,
            "config": [segment, {"tag": filtering["tag"], "values": [simple, level, sharpness, binary(deltas).hex()]},
                       {"tag": quantizer["tag"], "values": [base, binary(quantizer_adjustments).hex()]}],
            "modes": [*modes["values"][:4], *table_values(modes["values"][4])],
            "next": context_values(following), "cursor": reader}


def verify_inter(command):
    manifest = json.loads((fixtures / "inter.json").read_text())
    # A libvpx video sequence and a hand-authored sequence exercising header
    # inheritance, temporary entropy updates and cross-reference copies.
    for name, frames in manifest["clips"].items():
        container = (fixtures / name).read_bytes()
        offset = 32
        for index, expected in enumerate(frames):
            size = struct.unpack_from("<I", container, offset)[0]
            data = container[offset + 12:offset + 12 + size]
            offset += 12 + size
            if "key" in expected:
                context = ok(request(command, "key_context", data), "Saved")
                assert context_values(context) == expected["key"], name
                assert request(command, "inter", data, context) == refused("Unsupported")
            else:
                frame = ok(request(command, "inter", data, context), "Frame")
                assert inter_values(frame) == expected, (name, index)
                context = frame["values"][7]
                end = expected["tag"][2]
                assert request(command, "inter", data[:end - 1], context) == refused("Malformed"), (name, index)
        assert offset == len(container), name
    bad_copy = bytes.fromhex(manifest["reserved_copy"])
    assert request(command, "inter", bad_copy, context) == refused("Malformed")

    vectors = manifest["motion"]
    probabilities = {"bytes": vectors["probs"]}
    for payload, y, x in vectors["cases"]:
        vector = request(command, "motion", bytes.fromhex(payload), probabilities)
        assert vector["tag"] == "Delta" and vector["values"][:2] == [y, x], (y, x, vector)
    assert request(command, "motion", b"", probabilities) == "Invalid"

    initial = {"tag": "Frames", "values": ["last", "gold", "alt"]}
    for golden in ("Keep", "Last", "Other", "Current"):
        for alternate in ("Keep", "Last", "Other", "Current"):
            copied_alt = {"Keep": "alt", "Last": "last", "Other": "gold", "Current": "alt"}[alternate]
            wanted_gold = {"Keep": "gold", "Last": "last", "Other": copied_alt, "Current": "new"}[golden]
            wanted_alt = "new" if alternate == "Current" else copied_alt
            for update_last in (False, True):
                policy = {"tag": "Update", "values": [golden, alternate, False, False, update_last, False]}
                result = request(command, "update", b"new", initial, policy)
                assert result == {"tag": "Frames", "values": ["new" if update_last else "last", wanted_gold, wanted_alt]}, policy


def verify_prediction(command):
    manifest = json.loads((fixtures / "prediction.json").read_text())
    seen = set()
    layouts = set()
    for name, expected_frames in manifest.items():
        container = (fixtures / name).read_bytes()
        offset = 32
        for index, expected in enumerate(expected_frames):
            size = struct.unpack_from("<I", container, offset)[0]
            data = container[offset + 12:offset + 12 + size]
            offset += 12 + size
            if expected is None:
                width, height = (word & 16383 for word in struct.unpack_from("<HH", data, 6))
                count = ((width + 15) // 16) * ((height + 15) // 16)
                context = ok(request(command, "key_context", data), "Saved")
                block_data = ok(request(command, "blocks", data, width * height), "Coded")["values"]
                modes = binary(block_data[4])
                previous = binary(request(command, "key_map", modes))
                assert previous == modes[::20] and len(previous) == count
                continue
            header = ok(request(command, "inter", data, context), "Frame")
            previous_arg = {"bytes": previous.hex()}
            grid = request(command, "grid", data, header, width, height, previous_arg)
            assert grid["tag"] == "Decoded", (name, index)
            cols, rows, records, ids, cursor = grid["values"]
            records = binary(records)
            ids = binary(ids)
            assert cols * rows == count and len(records) == 88 * count, (name, index)
            assert hashlib.sha256(records).hexdigest() == expected["modes"], (name, index)
            assert ids.hex() == expected["segments"] and cursor == expected["reader"], (name, index)
            seen.update(records[2::88])
            layouts.update(layout for layout in records[21::88] if layout != 255)
            picture = ok(request(command, "inter_blocks", data, header, width, height, previous_arg, width * height), "Prepared")
            prepared, segments = picture["values"]
            assert prepared["tag"] == "Data" and binary(segments) == ids
            frame, flags = prepared["values"]
            assert frame["tag"] == "Coded" and frame["values"][:4] == [width, height, cols, rows]
            assert binary(frame["values"][4]) == records and len(binary(flags)) == count
            coefficients = binary(frame["values"][5])
            assert len(coefficients) == 800 * count
            assert hashlib.sha256(coefficients).hexdigest() == expected["coefficients"], (name, index)
            if index == 1:
                assert request(command, "inter_blocks", data, header, width, height, previous_arg, width * height - 1) == refused("OutputLimit")
                assert request(command, "grid", data, header, width, height, {"bytes": "00"}) == "Invalid"
                assert header["values"][4]["values"][0] == "Disabled"
                carried = bytes(i % 4 for i in range(count))
                reused = request(command, "grid", data, header, width, height, {"bytes": carried.hex()})
                assert binary(reused["values"][3]) == carried and binary(reused["values"][2])[::88] == carried
            previous = ids
            context = header["values"][7]
        assert offset == len(container), name
    assert {4, 5, 6, 7, 8, 9} <= seen and layouts == {0, 1, 2, 3}


def verify_playback(command):
    # Both FFmpeg's VP8 decoder and libvpx produce these cropped YUV planes.
    manifest = json.loads((fixtures / "playback.json").read_text())
    decoder = "Empty"
    assert request(command, "play", b"", decoder, 0) == refused("Malformed")
    for name, reference in manifest.items():
        hidden = name == "profile-hidden.ivf"
        container = (fixtures / ("profile-0.ivf" if hidden else name)).read_bytes()
        width, height = struct.unpack_from("<HH", container, 12)
        limit = width * height
        chroma = ((width + 1) // 2) * ((height + 1) // 2)
        offset = 32
        for index, digest in enumerate(reference):
            size = struct.unpack_from("<I", container, offset)[0]
            data = container[offset + 12:offset + 12 + size]
            offset += 12 + size
            if hidden and index == 1:
                data = bytes([data[0] & ~16]) + data[1:]
            if index == 0:
                assert request(command, "play", data, decoder, limit - 1) == refused("OutputLimit")
            if index == 1:
                assert request(command, "play", data, "Empty", limit) == refused("Malformed")
                assert request(command, "play", data, decoder, limit - 1) == refused("OutputLimit")
            show, image, decoder = ok(request(command, "play", data, decoder, limit), "Decoded")["values"]
            assert image["tag"] == "Yuv420" and image["values"][:2] == [width, height], (name, index)
            y, u, v = map(binary, image["values"][2:])
            assert (len(y), len(u), len(v)) == (limit, chroma, chroma), (name, index)
            assert show is (digest is not None), (name, index)
            assert hashlib.sha256(y + u + v).hexdigest() == (
                manifest["profile-0.ivf"][index] if digest is None else digest), (name, index)
        assert offset == len(container), name


with tempfile.TemporaryDirectory(prefix="stdlib-vp8-", dir="build") as scratch:
    work = Path(scratch).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["webp_vp8","vp8_video"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}'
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

fn key_context(data: String) -> Result<vp8_inter.Context, vp8.Error> effects {} {
  return match (vp8.keyframe(data)) {
    Ok(header) => Result::<vp8_inter.Context, vp8.Error>.Ok(vp8_inter.start(header)),
    Err(error) => Result::<vp8_inter.Context, vp8.Error>.Err(error),
  };
}

fn inter(data: String, previous: vp8_inter.Context) -> Result<vp8_inter.Header, vp8.Error> effects {} {
  return vp8_inter.header(data, previous);
}

fn motion(data: String, probabilities: String) -> vp8_motion.Motion effects {} {
  return vp8_motion.delta(data, text.length(data), probabilities, vp8_bool.begin(data, 0, text.length(data)));
}

fn update(current: String, buffers: vp8_inter.Buffers, policy: vp8_inter.References) -> vp8_inter.Buffers effects {} {
  return vp8_inter.update(buffers, current, policy);
}

fn key_map(modes: String) -> String effects {} {
  return vp8_inter_modes.key_segments(modes);
}

fn grid(data: String, header: vp8_inter.Header, width: Int, height: Int, previous: String) -> vp8_inter_modes.Grid effects {} {
  return vp8_inter_modes.read(data, header, width, height, previous);
}

fn inter_blocks(data: String, header: vp8_inter.Header, width: Int, height: Int, previous: String, limit: Int) -> Result<vp8_inter_blocks.Picture, vp8_blocks.Error> effects {}
  requires limit >= 0;
{
  return vp8_inter_blocks.decode(data, header, width, height, previous, limit);
}

fn play(data: String, decoder: vp8_video.Decoder, limit: Int) -> Result<vp8_video.Step, vp8_blocks.Error> effects {}
  requires limit >= 0;
{
  return vp8_video.decode(data, decoder, limit);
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
        verify_inter(command)
        verify_prediction(command)
        verify_playback(command)

print("Amber VP8 keyframes, interframe syntax and the reconstructed video match reference fixtures")
