import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=300)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *values):
    args = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    data = json.dumps({"function": f"probe.{name}", "args": args}).encode()
    result = invoke(host, request=data)
    if result == "None":
        return None
    if isinstance(result, dict) and result.get("tag") == "Some":
        result, = result["values"]
    return result


def raw(wire):
    if isinstance(wire, dict):
        return bytes.fromhex(wire["bytes"])
    return wire.encode()


def reference_aead(key, nonce, aad, plaintext):
    script = """
const { createCipheriv } = require("node:crypto");
const input = require("node:fs").readFileSync(0, "utf8");
const [key, nonce, aad, plaintext] = JSON.parse(input).map(hex => Buffer.from(hex, "hex"));
const cipher = createCipheriv("chacha20-poly1305", key, nonce, {authTagLength: 16});
cipher.setAAD(aad, {plaintextLength: plaintext.length});
const ciphertext = Buffer.concat([cipher.update(plaintext), cipher.final(), cipher.getAuthTag()]);
console.log(JSON.stringify(ciphertext.toString("hex")));
"""
    inputs = json.dumps([value.hex() for value in (key, nonce, aad, plaintext)]).encode()
    return bytes.fromhex(invoke([node, "-e", script], request=inputs))


def reference_tls(key, iv, sequence, inner):
    aad = bytes.fromhex("170303") + (len(inner) + 16).to_bytes(2, "big")
    nonce = bytes(a ^ b for a, b in zip(iv, sequence.to_bytes(12, "big")))
    return aad + reference_aead(key, nonce, aad, inner)


def poly_reference(key, message):
    r = int.from_bytes(key[:16], "little") & 0x0ffffffc0ffffffc0ffffffc0fffffff
    s = int.from_bytes(key[16:], "little")
    accumulator = 0
    for first in range(0, len(message), 16):
        word = int.from_bytes(message[first:first + 16] + bytes([1]), "little")
        accumulator = (accumulator + word) * r % ((1 << 130) - 5)
    return ((accumulator + s) % (1 << 128)).to_bytes(16, "little")


def flip(data, index):
    return data[:index] + bytes([data[index] ^ 1]) + data[index + 1:]


# RFC 8439 2.3.2, 2.5.2 and 2.8.2.
key = bytes(range(32))
block_nonce = bytes.fromhex("000000090000004a00000000")
block_reference = bytes.fromhex(
    "10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4e"
    "d2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"
)
poly_key = bytes.fromhex("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b")
poly_message = b"Cryptographic Forum Research Group"
poly_tag = bytes.fromhex("a8061dc1305136c6c22b8baf0c0127a9")
aead_key = bytes(range(0x80, 0xa0))
aead_nonce = bytes.fromhex("070000004041424344454647")
associated = bytes.fromhex("50515253c0c1c2c3c4c5c6c7")
message = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it."
sealed = bytes.fromhex(
    "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6"
    "3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36"
    "92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc"
    "3ff4def08e4b7a9de576d26586cec64b61161ae10b594f09e26a7e902ecbd0600691"
)

rng = random.Random(8439)
vectors = []
for aad_size, message_size in ((0, 0), (1, 1), (15, 15), (16, 16), (17, 17), (31, 63),
                               (32, 64), (33, 65), (63, 128), (64, 129), (65, 623)):
    k, n = rng.randbytes(32), rng.randbytes(12)
    aad, plaintext = rng.randbytes(aad_size), rng.randbytes(message_size)
    vectors.append((k, n, aad, plaintext, reference_aead(k, n, aad, plaintext)))

iv = bytes(range(12))
records = []
for sequence, kind, contents, padding in (
    (0, 23, b"", 0), (1, 22, b"\x08\x00\x00\x00", 7), (2, 21, b"\x01\x00", 63),
    (0x0123456789abcdef, 23, rng.randbytes(65) + b"\x00", 15),
    ((1 << 64) - 1, 23, b"\x00\x00", 64), (256, 23, b"\x00", 16383),
):
    inner = contents + bytes([kind]) + bytes(padding)
    records.append((sequence, kind, contents, padding, reference_tls(key, iv, sequence, inner)))

invalid_inner = [
    reference_tls(key, iv, 7, inner)
    for inner in (b"\x00", b"\x00" * 16, b"a\x14\x00", b"\x15\x00", b"\x02\x15", b"\x01\x00\x02\x00\x15",
                  b"\x16", b"x" * 16385 + b"\x17")
]


def check(host):
    assert raw(call(host, "block", key, block_nonce, 1)) == block_reference
    last = raw(call(host, "block", key, block_nonce, (1 << 32) - 1))
    assert raw(call(host, "stream", key, block_nonce, (1 << 32) - 1, bytes(64))) == last
    assert call(host, "stream", key, block_nonce, (1 << 32) - 1, bytes(65)) is None
    assert call(host, "stream", key, block_nonce, 1 << 32, b"") is None
    assert raw(call(host, "poly", poly_key, poly_message)) == poly_tag
    for size in (0, 1, 15, 16, 17, 32, 257):
        data = bytes([255]) * size
        assert raw(call(host, "poly", bytes([255]) * 32, data)) == poly_reference(bytes([255]) * 32, data)

    assert raw(call(host, "seal", aead_key, aead_nonce, associated, message)) == sealed
    assert raw(call(host, "open_aead", aead_key, aead_nonce, associated, sealed)) == message
    for k, n, aad, plaintext, encrypted in vectors:
        assert raw(call(host, "seal", k, n, aad, plaintext)) == encrypted
        assert raw(call(host, "open_aead", k, n, aad, encrypted)) == plaintext
    for index in (0, *range(len(sealed) - 16, len(sealed))):
        assert call(host, "open_aead", aead_key, aead_nonce, associated, flip(sealed, index)) is None
    for k, n, aad, encrypted in (
        (flip(aead_key, 0), aead_nonce, associated, sealed), (aead_key, aead_nonce[1:], associated, sealed),
        (aead_key, aead_nonce, flip(associated, 0), sealed), (aead_key, aead_nonce, associated, sealed[:-1]),
        (aead_key, aead_nonce, associated, bytes(15)),
    ):
        assert call(host, "open_aead", k, n, aad, encrypted) is None
    assert call(host, "seal", aead_key[:-1], aead_nonce, associated, message) is None

    for number, kind, contents, padding, frame in records:
        assert raw(call(host, "protect", key, iv, number, kind, contents, padding)) == frame
        assert call(host, "header", frame[:5]) == len(frame) - 5
        decoded = call(host, "unprotect", key, iv, number, frame)
        assert decoded["tag"] == "Fragment"
        got_kind, got_contents = decoded["values"]
        assert got_kind == kind and raw(got_contents) == contents
    frame = records[1][-1]
    assert call(host, "unprotect", key, iv, 2, frame) is None
    for invalid in (frame[:4], frame[:-1], frame + bytes(1), flip(frame, 0), flip(frame, 1),
                    flip(frame, 4), flip(frame, 5), flip(frame, len(frame) - 1), *invalid_inner):
        number = 7 if invalid in invalid_inner else 1
        assert call(host, "unprotect", key, iv, number, invalid) is None
    for sequence, kind, content, padding in (
        (-1, 23, b"", 0), (1 << 64, 23, b"", 0), (0, 20, b"x", 0), (0, 21, b"", 0),
        (0, 21, b"\x02", 0), (0, 21, b"\x01\x00\x02\x00", 0),
        (0, 22, b"", 0), (0, 23, b"", -1), (0, 23, b"x", 16384), (0, 23, bytes(16385), 0),
    ):
        assert call(host, "protect", key, iv, sequence, kind, content, padding) is None


source = """module probe layer app;
fn block(key: String, nonce: String, counter: Index<4294967296>) -> String effects {}
  requires text.length(key) == 32 && text.length(nonce) == 12;
{
  return chacha20.block(key, nonce, counter);
}
fn stream(key: String, nonce: String, counter: Int, value: String) -> Option<String> effects {} {
  return chacha20.xor_stream(key, nonce, counter, value);
}
fn poly(key: String, value: String) -> String effects {}
  requires text.length(key) == 32;
{
  return poly1305.tag(key, value);
}
fn seal(key: String, nonce: String, aad: String, plaintext: String) -> Option<String> effects {} {
  return chacha20_poly1305.seal(key, nonce, aad, plaintext);
}
fn open_aead(key: String, nonce: String, aad: String, sealed: String) -> Option<String> effects {} {
  return chacha20_poly1305.open(key, nonce, aad, sealed);
}
fn protect(key: String, iv: String, sequence: Int, kind: Int, content: String, padding: Int) -> Option<String> effects {} {
  return tls13_record.seal(key, iv, sequence, kind, content, padding);
}
fn unprotect(key: String, iv: String, sequence: Int, frame: String) -> Option<tls13_record.Record> effects {} {
  return tls13_record.open(key, iv, sequence, frame);
}
fn header(value: String) -> Option<Int> effects {} {
  return tls13_record.ciphertext_size(value);
}
"""


with tempfile.TemporaryDirectory(prefix="stdlib-tls13-record-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = {"stdlib": ["tls13_record"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}}}
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "record.proof"
    count = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count

    windows = sys.platform == "win32"
    native_target = "x86_64-windows" if windows else "x86_64-linux"
    output = work / "products"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--out-dir", output,
           "--target", native_target, "--target", "wasm32-wasip3", "--target", "wasm32-browser")
    exe = output / (native_target + (".exe" if windows else ""))
    preview = output / "wasm32-wasip3.wasm"
    browser = output / "wasm32-browser.wasm"
    for host in ([str(exe.resolve())], [wasmtime, "run", str(preview.resolve())],
                 [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]):
        check(host)

print(f"ChaCha20-Poly1305 and TLS 1.3 records passed on native, Preview 3 and browser AOT ({count} audited obligations)")
