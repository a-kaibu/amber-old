import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module, node = (str(Path(path).resolve()) for path in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
suffix = ".exe" if windows else ".elf"
environment = {**os.environ, "PATH": ""}
uint64_limit = 2**64


def invoke(host, *arguments, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=180)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


def call(host, function, *arguments, fails=False):
    request = json.dumps({"function": f"cbor.{function}", "args": arguments}).encode()
    result = invoke(host, request=request, fails=fails)
    return result if fails else json.loads(result.stdout)


def wire(data):
    try:
        return data.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": data.hex()}


def some(value):
    return {"tag": "Some", "values": [value]}


def reference_head(major, argument):
    if argument < 24:
        return bytes([major * 32 + argument])
    for information, width in ((24, 1), (25, 2), (26, 4), (27, 8)):
        if argument < 256**width:
            return bytes([major * 32 + information]) + argument.to_bytes(width, "big")
    raise ValueError(argument)


with tempfile.TemporaryDirectory(prefix="cbor-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "codec"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["cbor"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    (project / "codec.amber").write_text(r"""module codec layer app;
fn encode_example() -> String effects {}
    ensures result == "\x19\x01\xf4";
{
    return cbor.encode_int(500);
}
""", encoding="utf-8")
    proof = work / "codec.proof"
    cache = work / "proof-cache"
    obligations = json.loads(invoke(native, "certify", project, proof, "--cache", cache).stdout)["proved"]
    assert obligations > 0
    assert json.loads(invoke(wasi, "audit", project, proof).stdout)["certified"] == obligations

    exe = work / f"codec{suffix}"
    component = work / "codec.component.wasm"
    browser = work / "codec.wasm"
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", component)
    invoke(native, "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(component.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    boundaries = (0, 23, 24, 255, 256, 65535, 65536, 2**32 - 1, 2**32, uint64_limit - 1)
    for host in hosts:
        for integer, encoded in ((500, "1901f4"), (-500, "3901f3")):
            assert call(host, "encode_int", integer) == wire(bytes.fromhex(encoded))
            assert call(host, "decode_int", wire(bytes.fromhex(encoded))) == some(integer)
        for argument in boundaries:
            for major, integer in ((0, argument), (1, -1 - argument)):
                encoded = wire(reference_head(major, argument))
                assert call(host, "encode_int", integer) == encoded, (host, integer)
                assert call(host, "decode_int", encoded) == some(integer), (host, integer)
        for major in range(2, 7):
            argument = 256 + major
            head = reference_head(major, argument)
            assert call(host, "encode_head", major, argument) == wire(head)
            expected = some({"tag": "Argument", "values": [major, argument, len(head)]})
            assert call(host, "decode_head", wire(head + b"remainder")) == expected
            assert call(host, "decode_head_at", wire(b"\xff\xff" + head + b"remainder"), 2) == expected
        for data in (b"", b"\x00\xff", "雪".encode(), bytes(range(256))):
            encoded = wire(reference_head(2, len(data)) + data)
            assert call(host, "encode_bytes", wire(data)) == encoded
            assert call(host, "decode_bytes", encoded) == some(wire(data))
        for text in ("", "A\u0000雪😀", "\U0010ffff", "A雪😀" * 512):
            raw = text.encode("utf-8")
            item = reference_head(3, len(raw)) + raw
            assert call(host, "encode_text", text) == some(wire(item))
            assert call(host, "decode_text", wire(item)) == some(text)
            assert call(host, "validate_text", wire(b"\x81" + item)) is True
            assert call(host, "decode_text", wire(item + b"\xf6")) == "None"
        for raw in (b"\xc0\xae", b"\xed\xa0\x80", b"\xf4\x90\x80\x80", b"\xe2\x82"):
            item = reference_head(3, len(raw)) + raw
            assert call(host, "encode_text", wire(raw)) == "None"
            assert call(host, "decode_text", wire(item)) == "None"
            assert call(host, "validate_text", wire(item)) is False
            assert call(host, "is_well_formed_item", wire(item)) is True
        assert call(host, "decode_text", wire(b"\x41\xff")) == "None"
        assert call(host, "validate_text", wire(b"\x41\xff")) is True
        for whole in (bytes.fromhex(raw) for raw in ("8261c280", "a161ff01", "c061ff")):
            assert call(host, "is_well_formed_item", wire(whole)) is True
            assert call(host, "validate_text", wire(whole)) is False
        for invalid in ("", "\x18", "\x19\x01", "\x1a\x00", "\x1b\x00", "\x1c", "\x1f",
                        "\x18\x17", "\x19\x00\xff", "\x1a\x00\x00\xff\xff",
                        "\x1b\x00\x00\x00\x00\xff\xff\xff\xff", "\xff"):
            invalid = wire(invalid.encode("latin1"))
            assert call(host, "decode_head", invalid) == "None", invalid
            assert call(host, "decode_int", invalid) == "None", invalid
        assert call(host, "decode_int", "\x00\x00") == "None"
        assert call(host, "decode_int", "\x40") == "None"
        for invalid in ("\x00", "\x41", "\x40\x00", "\x42a", "\x5f\xff"):
            assert call(host, "decode_bytes", wire(invalid.encode("latin1"))) == "None", invalid
        for too_large in (-uint64_limit - 1, uint64_limit):
            assert b"E_PRECONDITION" in call(host, "encode_int", too_large, fails=True).stderr

        for item in (bytes.fromhex(raw) for raw in (
            "8301820203820405", "a26161016162820203", "c11a514b67b0",
            "82f4f5", "f6", "f7", "f820", "f90000", "fa3f800000",
            "fb3ff0000000000000", "80", "a0", "40", "60",
        )):
            assert call(host, "is_well_formed_item", wire(item)) is True, item
            assert call(host, "item_end", wire(item), 0) == some(len(item)), item
            assert call(host, "item_end", wire(b"\xff\xff" + item + b"\xf6"), 2) == some(len(item) + 2)
            assert call(host, "is_well_formed_item", wire(item + b"\xf6")) is False, item
        for malformed in (bytes.fromhex(raw) for raw in (
            "", "82", "83018202038204", "a2010203", "c1", "c18201",
            "9bffffffffffffffff", "bbffffffffffffffff", "9f01ff", "5f4100ff",
            "f81f", "f901", "fa3f8000", "fc", "ff", "811800", "6261", "4341",
        )):
            assert call(host, "item_end", wire(malformed), 0) == "None", malformed
            assert call(host, "is_well_formed_item", wire(malformed)) is False, malformed
        for offset in (-1, 1, 2**80):
            assert call(host, "item_end", "\x00", offset) == "None"
            assert call(host, "decode_head_at", "\x00", offset) == "None"

        array_items = bytes.fromhex("01820203")
        map_items = bytes.fromhex("6161016162820203")
        tagged_item = bytes.fromhex("1a514b67b0")
        for constructor, argument, payload, prefix in (
            ("wrap_array", 2, array_items, b"\x82"),
            ("wrap_map", 2, map_items, b"\xa2"),
            ("wrap_tag", 1, tagged_item, b"\xc1"),
            ("wrap_array", 0, b"", b"\x80"),
            ("wrap_map", 0, b"", b"\xa0"),
        ):
            assert call(host, constructor, argument, wire(payload)) == some(wire(prefix + payload))
            assert call(host, "is_well_formed_item", wire(prefix + payload)) is True
            assert call(host, constructor, argument, wire(payload + b"\x00")) == "None"
        for constructor, argument, payload in (
            ("wrap_array", 3, array_items), ("wrap_map", 1, map_items),
            ("wrap_tag", 1, b""), ("wrap_tag", 1, b"\x81"),
            ("wrap_array", 1, b"\x61\xff"), ("wrap_map", 1, b"\x61\xff\x01"),
            ("wrap_tag", 1, b"\x61\xff"),
        ):
            assert call(host, constructor, argument, wire(payload)) == "None"

        depth = 4096
        for large in (b"\x81" * depth + b"\x00", reference_head(4, depth) + b"\xf6" * depth):
            assert call(host, "item_end", wire(large), 0) == some(len(large))
            assert call(host, "item_end", wire(large[:-1]), 0) == "None"

    invalid_cursor = work / "invalid-cursor"
    invalid_cursor.mkdir()
    (invalid_cursor / "policy.json").write_text(json.dumps({
        "stdlib": ["utf8"],
        "layers": {"stdlib": {"depends_on": [], "effects": []}},
    }), encoding="utf-8")
    source = Path("stdlib/cbor.amber").read_text(encoding="utf-8")
    guard = "if width > 0 && end <= text.length(value)"
    assert source.count(guard) == 1
    (invalid_cursor / "cbor.amber").write_text(
        source.replace(guard, "if end <= text.length(value)"), encoding="utf-8",
    )
    checked = invoke(native, "check", invalid_cursor, "--json", fails=True)
    diagnostic, = json.loads(checked.stdout)["diagnostics"]
    assert diagnostic["code"] == "E_MEASURE" and "cbor.step_item" in diagnostic["message"], diagnostic
    assert "a_value" in diagnostic["counterexample"], diagnostic

print("CBOR scalars, UTF-8 text and nested definite items agree on native, Preview 3 and browser AOT")
