import base64
import binascii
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


def invoke(host, *arguments, request=None, fails=False):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    assert (result.returncode != 0) == fails, (command, result.stdout, result.stderr)
    return result


def wire(raw):
    try:
        return raw.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": raw.hex()}


def call(host, function, value, fails=False):
    request = json.dumps({"function": function, "args": [value]}).encode()
    result = invoke(host, request=request, fails=fails)
    return result if fails else json.loads(result.stdout)


def decoded(group):
    try:
        raw = base64.b64decode(group, validate=True)
    except (binascii.Error, ValueError):
        return "None"
    # Python accepts non-zero unused pad bits, so require the canonical encoding.
    if base64.b64encode(raw) != group:
        return "None"
    return {"tag": "Some", "values": [wire(raw)]}


with tempfile.TemporaryDirectory(prefix="base64-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "codec"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["base64"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []}},
    }), encoding="utf-8")
    (project / "codec.amber").write_text("""module codec layer app;
fn encode(value: String) -> String effects {}
    requires text.length(value) <= 3;
{
    return base64.encode_block(value);
}
fn decode(value: String) -> Option<String> effects {} {
    return base64.decode_block(value);
}
fn roundtrip(value: String) -> Option<String> effects {}
    requires text.length(value) <= 3;
    ensures result == Option::<String>.Some(value);
{
    return base64.decode_block(base64.encode_block(value));
}
""", encoding="utf-8")
    certificate = work / "codec.proof"
    certified = json.loads(invoke(native, "certify", project, certificate).stdout)["proved"]
    assert certified > 0
    invoke(wasi, "audit", project, certificate)

    executable = work / f"codec{suffix}"
    cross_executable = work / f"from-preview3{suffix}"
    component = work / "codec.wasm"
    browser = work / "codec-browser.wasm"
    for host, product in ((native, executable), (wasi, cross_executable)):
        invoke(host, "build", project, "--aot", "--target", target, "-o", product)
    assert executable.read_bytes() == cross_executable.read_bytes()
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", component)
    invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
    apps = (
        [str(executable.resolve())],
        [wasmtime, "run", str(component.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    for raw in (b"", b"f", b"fo", b"foo", b"\0", b"\xff\xfe", b"\xfb\xff\xff",
                b"\xff\0\x80", "雪".encode()):
        group = base64.b64encode(raw)
        for app in apps:
            assert call(app, "codec.encode", wire(raw)) == group.decode("ascii"), (raw, app)
            assert call(app, "codec.decode", group.decode("ascii")) == decoded(group), (group, app)
            assert call(app, "codec.roundtrip", wire(raw)) == decoded(group), (raw, app)

    for app in apps:
        for group in (b"A", b"Zg", b"AAA", b"AAAAA", b"Zg==Zg==", b"====", b"=AAA", b"A=AA",
                      b"AA=A", b"Zh==", b"Zm9=", b"AA_A", b"AA-A", b"AAA\n", b"A\xffAA"):
            assert call(app, "codec.decode", wire(group)) == "None", (group, app)
        assert b"E_PRECONDITION" in call(app, "codec.encode", "four", fails=True).stderr

    # Exhaust the input byte range and the canonical padding cases.
    alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    for byte in range(256):
        raw = bytes([byte])
        assert call(apps[0], "codec.encode", wire(raw)) == base64.b64encode(raw).decode("ascii")
        group = b"AA" + raw + b"A"
        assert call(apps[0], "codec.decode", wire(group)) == decoded(group), group
    for byte in alphabet:
        symbol = bytes([byte])
        for group in (b"A" + symbol + b"==", b"AA" + symbol + b"="):
            assert call(apps[0], "codec.decode", group.decode("ascii")) == decoded(group), group

    for compiler in (native, wasi):
        run = invoke(compiler, "run", project, "codec.decode", "--args", '["AP8="]')
        assert json.loads(run.stdout)["result"] == decoded(b"AP8=")

    octets = bytes(range(256))
    for raw in (b"", b"foob", b"fooba", b"foobar",
                *(octets[:size] for size in range(4, 15)),
                octets * 4 + b"\0\xff", octets * 128):
        group = base64.b64encode(raw)
        for app in apps:
            assert call(app, "base64.encode", wire(raw)) == group.decode("ascii"), (len(raw), app)
            assert call(app, "base64.decode", group.decode("ascii")) == decoded(group), (len(raw), app)

    for group in (b"Zg==QUJD", b"Zm8=QUJD", b"QUJDZg==QUJD", b"QUJDAA=A",
                  b"QUJDZh==", b"QUJDZm9=", b"QUJDAAA", b"QUJDAAAA=",
                  b"QUJDAA_A", b"QUJDAAA\n", b"QUJDA\xffAA"):
        for app in apps:
            assert call(app, "base64.decode", wire(group)) == "None", (group, app)

    group = base64.b64encode(octets * 4).decode("ascii")
    for compiler in (native, wasi):
        encoded = invoke(compiler, "run", project, "base64.encode",
                         "--args", json.dumps([wire(octets * 4)]))
        assert json.loads(encoded.stdout)["result"] == group
        restored = invoke(compiler, "run", project, "base64.decode", "--args", json.dumps([group]))
        assert json.loads(restored.stdout)["result"] == decoded(group.encode("ascii"))

    altered = work / "altered"
    altered.mkdir()
    (altered / "policy.json").write_text(json.dumps({
        "stdlib": ["bytes"], "layers": {"stdlib": {"depends_on": [], "effects": []}},
    }), encoding="utf-8")
    source = Path("stdlib/base64.amber").read_text(encoding="utf-8")
    first_byte = "return bytes.from_byte((a * 4 + b / 16) % 256)"
    assert first_byte in source
    (altered / "base64.amber").write_text(
        source.replace(first_byte, "return bytes.from_byte((a * 4 + b / 16 + 1) % 256)"),
        encoding="utf-8",
    )
    for compiler in (native, wasi):
        rejected = invoke(compiler, "check", altered, "--json", fails=True)
        diagnostic, = json.loads(rejected.stdout)["diagnostics"]
        assert "obligation failed for base64.unpack" in diagnostic["message"], diagnostic
        assert {"a_a", "a_b"} <= diagnostic["counterexample"].keys(), diagnostic

    # An incorrect inverse alphabet must still expose an input that fails roundtrip.
    (altered / "policy.json").write_text(json.dumps({
        "stdlib": ["bytes"],
        "layers": {"app": {"depends_on": ["stdlib"], "effects": []},
                   "stdlib": {"depends_on": [], "effects": []}},
    }), encoding="utf-8")
    (altered / "codec.amber").write_bytes((project / "codec.amber").read_bytes())
    first_digits = r"\x00\x01\x02\x03"
    assert source.count(first_digits) == 1
    (altered / "base64.amber").write_text(
        source.replace(first_digits, r"\x01\x01\x02\x03"), encoding="utf-8",
    )
    invalid_proof = work / "invalid.proof"
    for compiler in (native, wasi):
        rejected = invoke(compiler, "check", altered, "--json", fails=True)
        diagnostic, = json.loads(rejected.stdout)["diagnostics"]
        assert "obligation failed for codec.roundtrip" in diagnostic["message"], diagnostic
        assert isinstance(diagnostic["counterexample"]["a_value"], str), diagnostic
        invoke(compiler, "certify", altered, invalid_proof, fails=True)
        invoke(compiler, "audit", altered, certificate, fails=True)
    assert not invalid_proof.exists()

    # The range of the outer remainder cannot make evaluation of the dividend safe.
    composition = project / "codec.amber"
    source = composition.read_text(encoding="utf-8")
    result = "    return base64.decode_block(base64.encode_block(value));"
    unsafe = "    let byte = bytes.from_byte((text.byte(value, 0) / 0) % 256);"
    assert result in source
    composition.write_text(source.replace(result, unsafe + "\n" + result), encoding="utf-8")
    for compiler in (native, wasi):
        rejected = invoke(compiler, "check", project, "--json", fails=True)
        diagnostic, = json.loads(rejected.stdout)["diagnostics"]
        assert "obligation failed for codec.roundtrip" in diagnostic["message"], diagnostic
        assert "a_value" in diagnostic["counterexample"], diagnostic

print("Base64 blocks and multi-block inputs match the canonical encoding on native, Preview 3 and browser AOT")
