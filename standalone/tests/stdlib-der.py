import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def invoke(host, *args, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True,
                            env={**os.environ, "PATH": ""}, timeout=180)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def tagged(tag, *values):
    return {"tag": tag, "values": list(values)}


def some(value):
    return tagged("Some", value)


def wire(value):
    try:
        return value.decode("utf-8")
    except UnicodeDecodeError:
        return {"bytes": value.hex()}


def call(host, name, *values):
    args = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    return invoke(host, request=json.dumps({"function": f"probe.{name}", "args": args}).encode())


def tlv(tag, body):
    size = len(body)
    if size < 128:
        length = bytes([size])
    else:
        digits = size.to_bytes((size.bit_length() + 7) // 8, "big")
        length = bytes([128 + len(digits)]) + digits
    return bytes([tag]) + length + body


def check(host):
    def element(value, first=0, limit=None):
        return call(host, "element", value, first, len(value) if limit is None else limit)

    for size in (0, 1, 127, 128, 255, 256, 65536):
        data = tlv(4, b"x" * size)
        assert element(data) == some(tagged("Value", 0, 4, False, len(data) - size, len(data)))

    nested = tlv(48, bytes.fromhex("0201000500"))
    assert element(nested) == some(tagged("Value", 0, 16, True, 2, 7))
    assert element(nested, 2, 7) == some(tagged("Value", 0, 2, False, 4, 5))
    assert element(nested, 5, 7) == some(tagged("Value", 0, 5, False, 7, 7))
    assert element(nested, 2, 4) == element(nested, -1) == element(nested, 3, 8) == "None"
    assert element(nested, 2**64) == "None"

    for encoded, cls, tag, nested in (
        ("5f1f00", 1, 31, False),
        ("bf810000", 2, 128, True),
        ("df" + "ff" * 8 + "7f00", 3, 2**63 - 1, False),
    ):
        data = bytes.fromhex(encoded)
        assert element(data) == some(tagged("Value", cls, tag, nested, len(data), len(data)))

    for encoded in ("", "04", "0000", "2000", "1f00", "1f801f00", "1f1e00", "1f8100",
                    "1f" + "ff" * 9 + "7f00", "04800000", "048101ab", "04820080",
                    "0482ff", "0484ffffffff", "0489" + "ff" * 9, "04ff"):
        assert element(bytes.fromhex(encoded)) == "None", encoded
    assert element(bytes.fromhex("04820080") + b"x" * 128) == "None"

    for encoded in ("00", "7f", "0080", "ff", "80", "ff7f", "0123456789abcdef"):
        value = bytes.fromhex(encoded)
        assert call(host, "integer", value, 0, len(value)) == some(wire(value))
    for encoded in ("", "0000", "007f", "ffff", "ff80"):
        value = bytes.fromhex(encoded)
        assert call(host, "integer", value, 0, len(value)) == "None"

    for encoded, expected in (("00", some(False)), ("ff", some(True)),
                              ("01", "None"), ("", "None"), ("0000", "None")):
        value = bytes.fromhex(encoded)
        assert call(host, "boolean", value, 0, len(value)) == expected

    for encoded, expected in (("00", some(tagged("Bits", 0, ""))),
                              ("0380", some(tagged("Bits", 3, wire(b"\x80")))),
                              ("00ff", some(tagged("Bits", 0, wire(b"\xff")))),
                              ("", "None"), ("01", "None"), ("08ff", "None"), ("0381", "None")):
        value = bytes.fromhex(encoded)
        assert call(host, "bits", value, 0, len(value)) == expected

    for encoded, expected in (("2a864886f70d01010b", True), ("81008000", False),
                              ("818000", True), ("8000", False), ("2a81", False), ("", False)):
        value = bytes.fromhex(encoded)
        assert call(host, "oid", value, 0, len(value)) is expected
    long_oid = b"\x2a" + b"\x01" * 8192
    assert call(host, "oid", long_oid, 0, len(long_oid)) is True

    tbs = tlv(48, tlv(2, b"\x01") + tlv(4, b"\xf0" * 128))
    oid = tlv(6, bytes.fromhex("2a864886f70d01010b"))
    signature = tlv(3, b"\x00\x00\xff\x80")
    for algorithm in (tlv(48, oid), tlv(48, oid + tlv(5, b""))):
        cert = tlv(48, tbs + algorithm + signature)
        expected = some(tagged("Signed", wire(tbs), wire(algorithm), 0, wire(b"\x00\xff\x80")))
        assert call(host, "certificate", cert) == expected
        for malformed in (cert[:-1], cert + b"\x00", tlv(49, tbs + algorithm + signature),
                          tlv(48, tbs + algorithm + signature + tlv(5, b"")),
                          tlv(48, tbs + algorithm + tlv(35, b"\x00\xff")),
                          tlv(48, tbs + algorithm + tlv(3, b"\x01\xff"))):
            assert call(host, "certificate", malformed) == "None"
    for algorithm in (tlv(48, b""), tlv(48, tlv(6, b"\x80\x00")),
                      tlv(48, oid + tlv(5, b"") * 2), tlv(48, tlv(4, b"\x2a"))):
        assert call(host, "certificate", tlv(48, tbs + algorithm + signature)) == "None"


source = """module probe layer app;
fn element(data: String, first: Int, end: Int) -> Option<der.Element> effects {} {
  return der.read_at(data, first, end);
}

fn integer(data: String, first: Int, end: Int) -> Option<String> effects {} {
  return der.integer_contents(data, first, end);
}

fn boolean(data: String, first: Int, end: Int) -> Option<Bool> effects {} {
  return der.boolean_contents(data, first, end);
}

fn bits(data: String, first: Int, end: Int) -> Option<der.BitString> effects {} {
  return der.bit_string_contents(data, first, end);
}

fn oid(data: String, first: Int, end: Int) -> Bool effects {} {
  return der.valid_oid_contents(data, first, end);
}

fn certificate(data: String) -> Option<x509.Envelope> effects {} {
  return x509.read_envelope(data);
}
"""


amber, wasmtime, component, node = (str(Path(argument).resolve()) for argument in sys.argv[1:5])
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"

with tempfile.TemporaryDirectory(prefix="stdlib-der-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["x509"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "der.proof"
    count = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count

    exe = work / ("der.exe" if windows else "der")
    preview = work / "der.component.wasm"
    browser = work / "der.wasm"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", preview)
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    for host in ([str(exe.resolve())], [wasmtime, "run", str(preview.resolve())],
                 [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]):
        check(host)

print(f"DER and X.509 envelope framing passed on native, Preview 3 and browser AOT ({count} audited obligations)")
