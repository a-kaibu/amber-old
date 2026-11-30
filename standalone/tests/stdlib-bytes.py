import json
import os
from pathlib import Path
import re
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
        "stdlib": ["bytes"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    (project / "packet.amber").write_text("""module packet layer app;
fn round16(value: Index<65536>) -> Int effects {}
    ensures result == value;
{
    return bytes.decode_u16_be(bytes.encode_u16_be(value));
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

    samples = {
        16: [0, 1, 255, 256, 0x1234, 0xC2A2, 65535],
        32: [0, 65535, 65536, 0x01020304, 0xF09F9880, 0x80FF0001, 2**32 - 1],
    }
    for bits, values in samples.items():
        for value in values:
            expected = binary(value.to_bytes(bits // 8, "big"))
            for app in apps:
                assert call(app, f"bytes.encode_u{bits}_be", value) == expected, (bits, value)
                assert call(app, f"bytes.decode_u{bits}_be", expected) == value, (bits, value)
            if bits == 16:
                assert call(apps[0], "packet.round16", value) == value

    for app in apps:
        for name, value in [
            ("bytes.from_byte", -1), ("bytes.from_byte", 256), ("bytes.encode_u32_be", 2**32),
            ("bytes.decode_u16_be", "雪"), ("bytes.decode_u32_be", {"bytes": "ff00"}),
        ]:
            assert b"E_PRECONDITION" in call(app, name, value, fails=True).stderr

    source = Path("stdlib/bytes.amber")
    go = work / "bytes.go"
    invoke(native, "emit-go", source, go)
    assert len(json.loads(invoke(wasi, "validate-go", source, go, "--strict").stdout)["verified"]) == 5

    # Check that the proof uses the byte values rather than the table's length.
    altered = work / "descending.amber"
    constructor = source.read_text(encoding="utf-8").split("fn encode_u16_be", 1)[0]
    descending = re.sub(
        r"\\x([0-9a-f]{2})", lambda byte: f"\\x{255 - int(byte.group(1), 16):02x}", constructor,
    )
    altered.write_text(descending, encoding="utf-8")
    wrong = invoke(native, "check", altered, "--json", fails=True)
    diagnostic, = json.loads(wrong.stdout)["diagnostics"]
    assert "obligation failed for from_byte" in diagnostic["message"] and "counterexample" in diagnostic
    altered.write_text(descending.replace("== value;", "== 255 - value;"), encoding="utf-8")
    invoke(native, "certify", altered, proof)
    invoke(wasi, "audit", altered, proof)

print("Verified byte construction and big-endian integer codecs agree in native and Preview 3")
