import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, module = (str(Path(path).resolve()) for path in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", module]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


def call(host, function, *arguments, fails=False):
    request = json.dumps({"function": function, "args": arguments}).encode()
    result = invoke(host, request=request, fails=fails)
    return result if fails else json.loads(result.stdout)


def binary(value):
    try:
        return value.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": value.hex()}


with tempfile.TemporaryDirectory(prefix="stdlib-bytes-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "packet"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["byteorder"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    (project / "packet.amber").write_text("""module packet layer app;
fn round16(value: Index<65536>) -> Int effects {}
    ensures result == value;
{
    return bytes.decode_u16_be(bytes.encode_u16_be(value));
}
fn round64(value: Index<18446744073709551616>) -> Int effects {}
    ensures result == value;
{
    return bytes.decode_u64_be(bytes.encode_u64_be(value));
}
""", encoding="utf-8")
    # The symbolic byte lookup must account for every run and both ends of the table.
    table = bytes(range(64)) + bytes(range(63, -1, -1)) + b"\xff" * 8
    literal = " +\n        ".join(
        '"' + "".join(f"\\x{byte:02x}" for byte in table[start:start + 32]) + '"'
        for start in range(0, len(table), 32)
    )
    lookup = project / "table.amber"
    lookup.write_text("""module table layer app;
fn lookup(position: Int) -> Int effects {}
    ensures result == if position < 0 { -1 }
        else { if position < 64 { position }
        else { if position < 128 { 127 - position }
        else { if position < 136 { 255 } else { -1 } } } };
{
    let entries = """ + literal + """;
    return text.byte(entries, position);
}
""", encoding="utf-8")

    proof = work / "packet.proof.json"
    invoke(native, "certify", project, proof)
    invoke(wasi, "audit", project, proof)
    native_app = work / ("packet.exe" if windows else "packet.elf")
    cross_app = work / ("from-preview3.exe" if windows else "from-preview3.elf")
    component = work / "packet.wasm"
    invoke(native, "build", project, "--aot", "--target", target, "-o", native_app)
    invoke(wasi, "build", project, "--aot", "--target", target, "-o", cross_app)
    assert native_app.read_bytes() == cross_app.read_bytes()
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", component)
    apps = ([str(native_app.resolve())], [wasmtime, "run", str(component.resolve())])

    for value in range(256):
        assert call(apps[0], "bytes.from_byte", value) == binary(bytes([value])), value
    for value in (0, 9, 127, 128, 194, 254, 255):
        assert call(apps[1], "bytes.from_byte", value) == binary(bytes([value])), value
    for position in (-9, -1, 0, 63, 64, 65, 127, 128, 135, 136, 2**120):
        expected = table[position] if 0 <= position < len(table) else -1
        for app in apps:
            assert call(app, "table.lookup", position) == expected, position

    samples = {
        16: [0, 1, 255, 256, 0x1234, 0xC2A2, 65535],
        32: [0, 65535, 65536, 0x01020304, 0xF09F9880, 0x80FF0001, 2**32 - 1],
        64: [0, 2**32 - 1, 2**32, 0x0102030405060708, 0x80FF00010000007F, 2**64 - 1],
    }
    for bits, values in samples.items():
        for value in values:
            expected = binary(value.to_bytes(bits // 8, "big"))
            for app in apps:
                assert call(app, f"bytes.encode_u{bits}_be", value) == expected, (bits, value)
                assert call(app, f"bytes.decode_u{bits}_be", expected) == value, (bits, value)
            if bits in (16, 64):
                assert call(apps[0], f"packet.round{bits}", value) == value

    for bits in (32, 64):
        for value in samples[bits]:
            expected = binary(value.to_bytes(bits // 8, "little"))
            for app in apps:
                assert call(app, f"byteorder.encode_u{bits}_le", value) == expected, (bits, value)
                packet = binary(b"H" + value.to_bytes(bits // 8, "little") + b"T")
                assert call(app, f"byteorder.decode_u{bits}_le_at", packet, 1) == value
    for value in samples[16]:
        packet = binary(b"H" + value.to_bytes(2, "big") + b"T")
        for app in apps:
            assert call(app, "byteorder.decode_u16_be_at", packet, 1) == value

    for app in apps:
        for name, value in [
            ("bytes.from_byte", -1), ("bytes.from_byte", 256), ("bytes.encode_u32_be", 2**32),
            ("bytes.encode_u64_be", 2**64), ("bytes.decode_u16_be", "雪"),
            ("bytes.decode_u32_be", {"bytes": "ff00"}), ("bytes.decode_u64_be", "1234567"),
            ("byteorder.encode_u32_le", 2**32), ("byteorder.encode_u64_le", 2**64),
        ]:
            assert b"E_PRECONDITION" in call(app, name, value, fails=True).stderr
        for bits, name in ((16, "decode_u16_be_at"), (32, "decode_u32_le_at"), (64, "decode_u64_le_at")):
            for offset in (-1, 2, 2**120):
                packet = "x" * (bits // 8 + 1)
                assert b"E_PRECONDITION" in call(app, "byteorder." + name, packet, offset, fails=True).stderr

    source = Path("stdlib/bytes.amber")
    go = work / "bytes.go"
    invoke(native, "emit-go", source, go)
    verified = json.loads(invoke(wasi, "validate-go", source, go, "--strict").stdout)["verified"]
    assert set(verified) == {"a_from_byte"} | {
        f"a_{direction}_u{bits}_be" for bits in samples for direction in ("encode", "decode")
    }

    # A different octet still has length one, so the value contract must reject it.
    altered = work / "descending.amber"
    constructor = source.read_text(encoding="utf-8").split("fn encode_u16_be", 1)[0]
    descending = constructor.replace("text.octet(value)", "text.octet(255 - value)")
    assert descending != constructor
    altered.write_text(descending, encoding="utf-8")
    wrong = invoke(native, "check", altered, "--json", fails=True)
    diagnostic, = json.loads(wrong.stdout)["diagnostics"]
    assert "obligation failed for from_byte" in diagnostic["message"] and "counterexample" in diagnostic
    altered.write_text(descending.replace("== value;", "== 255 - value;"), encoding="utf-8")
    invoke(native, "certify", altered, proof)
    invoke(wasi, "audit", altered, proof)

    original = lookup.read_text(encoding="utf-8")
    lookup.write_text(original.replace("127 - position", "126 - position"), encoding="utf-8")
    wrong = invoke(native, "check", project, "--json", fails=True)
    diagnostic, = json.loads(wrong.stdout)["diagnostics"]
    assert "obligation failed for table.lookup" in diagnostic["message"], diagnostic
    assert 64 <= diagnostic["counterexample"]["a_position"] < 128, diagnostic

print("Verified byte construction, integer codecs and literal tables agree in native and Preview 3")
