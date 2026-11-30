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
    obligations = json.loads(invoke(native, "certify", project, proof).stdout)["proved"]
    assert obligations > 0
    assert json.loads(invoke(wasi, "audit", project, proof).stdout)["certified"] == obligations

    exe = work / f"codec{suffix}"
    component = work / "codec.component.wasm"
    browser = work / "codec.wasm"
    invoke(native, "build", project, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", component)
    invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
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
        for data in (b"", b"\x00\xff", "雪".encode(), bytes(range(256))):
            encoded = wire(reference_head(2, len(data)) + data)
            assert call(host, "encode_bytes", wire(data)) == encoded
            assert call(host, "decode_bytes", encoded) == some(wire(data))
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

print("Preferred CBOR heads, integers and byte strings agree on Windows or Linux, Preview 3 and browser AOT")
