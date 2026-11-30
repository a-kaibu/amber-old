import hashlib
import hmac
import json
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile


def invoke(host, *args, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True,
                            env={**os.environ, "PATH": ""}, timeout=180)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *values):
    args = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    result = invoke(host, request=json.dumps({"function": f"probe.{name}", "args": args}).encode())
    if result == "None":
        return None
    if isinstance(result, dict) and result.get("tag") == "Some":
        result, = result["values"]
    return result.encode() if isinstance(result, str) else bytes.fromhex(result["bytes"])


def expand_reference(prk, info, length):
    parts = []
    block = b""
    for counter in range(1, (length + 31) // 32 + 1):
        block = hmac.digest(prk, block + info + bytes([counter]), "sha256")
        parts.append(block)
    return b"".join(parts)[:length]


def label_reference(secret, label, context, length):
    name = b"tls13 " + label
    encoded = length.to_bytes(2, "big") + bytes([len(name)]) + name + bytes([len(context)]) + context
    return expand_reference(secret, encoded, length)


def check(host):
    # RFC 4231 test cases 1, 2, 3 and 6.
    for key, data, expected in (
        (b"\x0b" * 20, b"Hi There", "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"),
        (b"Jefe", b"what do ya want for nothing?", "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
        (b"\xaa" * 20, b"\xdd" * 50, "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"),
        (b"\xaa" * 131, b"Test Using Larger Than Block-Size Key - Hash Key First",
         "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"),
    ):
        assert call(host, "mac", key, data) == bytes.fromhex(expected)

    data = random.Random(4231).randbytes(4096)
    for size in (0, 1, 63, 64, 65, 130):
        key = data[:size]
        assert call(host, "mac", key, b"") == hmac.digest(key, b"", "sha256")
        assert call(host, "chunks", key, data[:31], b"", data[31:65], data[65:]) == hmac.digest(key, data, "sha256")

    # RFC 5869 Appendix A cases 1–3.
    for salt, ikm, info, prk_hex, okm_hex in (
        (bytes(range(13)), b"\x0b" * 22, bytes(range(0xf0, 0xfa)),
         "077709362c2e32df0ddc3f0dc47bba6390b6c73bb50f9c3122ec844ad7c2b3e5",
         "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"),
        (bytes(range(0x60, 0xb0)), bytes(range(80)), bytes(range(0xb0, 0x100)),
         "06a6b88c5853361a06104c9ceb35b45cef760014904671014a193f40c15fc244",
         "b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c"
         "59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87"),
        (b"", b"\x0b" * 22, b"",
         "19ef24a32c717b167f33a91d6f648bdf96596776afdb6377ac434c1c293ccb04",
         "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"),
    ):
        prk, okm = bytes.fromhex(prk_hex), bytes.fromhex(okm_hex)
        assert call(host, "extract", salt, ikm) == prk
        assert call(host, "expand", prk, info, len(okm)) == okm
        assert call(host, "derive", salt, ikm, info, len(okm)) == okm
    for length in (0, 1, 31, 32, 33, 64, 65, 8160):
        assert call(host, "expand", prk, b"name", length) == expand_reference(prk, b"name", length)
    assert call(host, "expand", prk + b"x", b"", 33) == expand_reference(prk + b"x", b"", 33)
    for limit in (-1, 8161, 1 << 64):
        assert call(host, "expand", prk, b"", limit) is None
    assert call(host, "expand", prk[:-1], b"", 0) is None

    # RFC 8448 Section 3, handshake-derived secret and the server's Finished key.
    early = bytes.fromhex("33ad0a1c607ec03b09e6cd9893680ce210adf300aa1f2660e1b22e10f170f92a")
    assert call(host, "extract", bytes(32), bytes(32)) == early
    empty_hash = hashlib.sha256(b"").digest()
    derived = bytes.fromhex("6f2615a108c702c5678f54fc9dbab69716c076189c48250cebeac3576c3611ba")
    assert call(host, "secret", early, b"derived", empty_hash) == derived
    secret = bytes.fromhex("b67b7d690cc16c4e75e54213cb2d37b4e9c912bcded9105d42befd59d391ad38")
    assert call(host, "label", secret, b"key", b"", 16) == bytes.fromhex("3fce516009c21727d0f2e4e86ee403bc")
    assert call(host, "label", secret, b"iv", b"", 12) == bytes.fromhex("5d313eb2671276ee13000b30")
    finished_key = bytes.fromhex("008d3b66f816ea559f96b537e885c31fc068bf492c652f01f288a1d8cdc19fc8")
    assert call(host, "label", secret, b"finished", b"", 32) == finished_key
    server_transcript = bytes.fromhex("edb7725fa7a3473b031ec8ef65a2485493900138a2b91291407d7951a06110ed")
    server_finished = bytes.fromhex("9b9b141d906337fbd2cbdce71df4deda4ab42c309572cb7fffee5454b78f0718")
    assert call(host, "finished", secret, server_transcript) == server_finished
    transcript = hashlib.sha256(data).digest()
    assert call(host, "finished", secret, transcript) == hmac.digest(finished_key, transcript, "sha256")
    assert call(host, "label", secret, b"a" * 249, data[:255], 33) == label_reference(secret, b"a" * 249, data[:255], 33)
    for invalid in ((secret[:-1], b"key", b"", 16), (secret, b"", b"", 16),
                    (secret, b"a" * 250, b"", 16), (secret, b"key", data[:256], 16),
                    (secret, b"key", b"", -1), (secret, b"key", b"", 8161)):
        assert call(host, "label", *invalid) is None
    assert call(host, "secret", early, b"derived", b"") is None
    assert call(host, "finished", secret, b"") is None


source = """module probe layer app;
fn mac(key: String, message: String) -> String effects {} {
  return hmac_sha256.digest(key, message);
}

fn chunks(key: String, a: String, b: String, c: String, d: String) -> String effects {}
  ensures text.length(result) == 32;
{
  let first = hmac_sha256.update(hmac_sha256.init(key), a);
  let second = hmac_sha256.update(first, b);
  let third = hmac_sha256.update(second, c);
  return hmac_sha256.finish(hmac_sha256.update(third, d));
}

fn extract(salt: String, value: String) -> String effects {} {
  return hkdf_sha256.extract(salt, value);
}

fn expand(prk: String, info: String, size: Int) -> Option<String> effects {} {
  return hkdf_sha256.expand(prk, info, size);
}

fn derive(salt: String, value: String, info: String, size: Int) -> Option<String> effects {}
  ensures match (result) { Some(key) => text.length(key) == size, None => true, };
{
  return hkdf_sha256.expand(hkdf_sha256.extract(salt, value), info, size);
}

fn label(secret: String, label: String, context: String, size: Int) -> Option<String> effects {} {
  return tls13_kdf.expand_label(secret, label, context, size);
}

fn secret(secret: String, label: String, hash: String) -> Option<String> effects {} {
  return tls13_kdf.derive_secret(secret, label, hash);
}

fn finished(secret: String, hash: String) -> Option<String> effects {} {
  return tls13_kdf.finished_data(secret, hash);
}
"""


amber, wasmtime, component, node = (str(Path(argument).resolve()) for argument in sys.argv[1:5])
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"

with tempfile.TemporaryDirectory(prefix="stdlib-kdf-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["tls13_kdf"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "kdf.proof"
    count = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count

    exe = work / ("kdf.exe" if windows else "kdf")
    p3 = work / "kdf.component.wasm"
    browser = work / "kdf.wasm"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--cache", cache, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke([amber], "build", project, "--cache", cache, "--aot", "--target", "wasm32-browser", "-o", browser)
    for host in ([str(exe.resolve())], [wasmtime, "run", str(p3.resolve())],
                 [node, "standalone/tests/browser-command.mjs", str(browser.resolve())]):
        check(host)

print(f"HMAC, HKDF and TLS 1.3 key derivation passed on native, Preview 3 and browser AOT ({count} audited obligations)")
