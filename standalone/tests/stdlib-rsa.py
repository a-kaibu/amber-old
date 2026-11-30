import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}
message = b"Amber RSA signature fixture\x00\xff"
transcript = hashlib.sha256(b"CertificateVerify transcript fixture").digest()
rsa_oid = bytes.fromhex("06092a864886f70d010101")
sha256_rsa_oid = bytes.fromhex("06092a864886f70d01010b")
null = b"\x05\x00"


def invoke(host, *args, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=300)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *values):
    args = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    payload = json.dumps({"function": f"probe.{name}", "args": args}).encode()
    return invoke(host, request=payload)


def raw(value):
    return bytes.fromhex(value["bytes"]) if isinstance(value, dict) else value.encode()


def unb64(value):
    return base64.urlsafe_b64decode(value + "=" * (-len(value) % 4))


def u16(value):
    return value.to_bytes(2, "big")


def tlv(tag, value):
    size = len(value)
    width = (size.bit_length() + 7) // 8
    length = bytes([size]) if size < 128 else bytes([128 + width]) + size.to_bytes(width, "big")
    return bytes([tag]) + length + value


def integer(value):
    return tlv(2, value.to_bytes((value.bit_length() + 8) // 8, "big"))


def name(common):
    return tlv(48, tlv(49, tlv(48, bytes.fromhex("0603550403") + tlv(12, common))))


def signature_algorithm(parameters):
    return tlv(48, sha256_rsa_oid + parameters)


def signed_certificate(subject, issuer, issuer_name, subject_name, inner=None, outer=None, v3=True):
    inner = signature_algorithm(null) if inner is None else inner
    outer = signature_algorithm(null) if outer is None else outer
    version = tlv(160, integer(2)) if v3 else b""
    dates = tlv(48, tlv(23, b"250101000000Z") + tlv(23, b"350101000000Z"))
    tbs = tlv(48, version + integer(1) + inner + name(issuer_name) + dates + name(subject_name) + subject["spki"])
    signature = raw_sign(issuer, pkcs1_block(tbs, len(issuer["n"])))
    return tlv(48, tbs + outer + tlv(3, b"\x00" + signature))


def raw_sign(key, encoded):
    representative = int.from_bytes(encoded, "big")
    n = int.from_bytes(key["n"], "big")
    assert representative < n
    return pow(representative, key["d"], n).to_bytes(len(key["n"]), "big")


def pkcs1_block(data, size):
    digest_info = bytes.fromhex("3031300d060960864801650304020105000420") + hashlib.sha256(data).digest()
    return b"\x00\x01" + b"\xff" * (size - len(digest_info) - 3) + b"\x00" + digest_info


def pss_block(data, salt, bits):
    size = (bits + 7) // 8
    h = hashlib.sha256(bytes(8) + hashlib.sha256(data).digest() + salt).digest()
    db = bytes(size - 34 - len(salt)) + b"\x01" + salt
    mask = b"".join(hashlib.sha256(h + i.to_bytes(4, "big")).digest() for i in range((len(db) + 31) // 32))
    masked = bytearray(a ^ b for a, b in zip(db, mask))
    masked[0] &= 255 >> (8 * size - bits)
    return bytes(masked) + h + b"\xbc"


def encoded_certificate_verify(signature, scheme=0x0804):
    return u16(scheme) + u16(len(signature)) + signature


def reference_keys():
    script = """
const { constants, generateKeyPairSync, generatePrimeSync, sign } = require("node:crypto");
const [data, digest] = JSON.parse(require("node:fs").readFileSync(0, "utf8")).map(x => Buffer.from(x, "hex"));
const keys = [2048, 3072].map(modulusLength => {
    const { privateKey, publicKey } = generateKeyPairSync("rsa", {modulusLength});
    const f = (message, saltLength, hash = "sha256") => sign(hash, message,
      {key: privateKey, padding: constants.RSA_PKCS1_PSS_PADDING, saltLength}).toString("hex");
    const context = role => Buffer.concat([Buffer.alloc(64, 32), Buffer.from("TLS 1.3, " + role + " CertificateVerify"),
                                          Buffer.alloc(1), digest]);
    return {
        jwk: privateKey.export({format: "jwk"}),
        spki: publicKey.export({format: "der", type: "spki"}).toString("hex"),
        pkcs1: publicKey.export({format: "der", type: "pkcs1"}).toString("hex"),
        v15: sign("sha256", data, privateKey).toString("hex"),
        pss: f(data, 32),
        wrongSalt: f(data, 20),
        wrongHash: f(data, 48, "sha384"),
        server: f(context("server"), 32),
        client: f(context("client"), 32),
    };
});
let p;
do {
    p = generatePrimeSync(1024, {bigint: true});
} while ((p - 1n) % 65537n === 0n);
let q;
do {
    q = generatePrimeSync(1025, {bigint: true});
} while (p * q < (1n << 2048n) || (q - 1n) % 65537n === 0n);
console.log(JSON.stringify([keys, p.toString(), q.toString()]));
"""
    keys, p, q = invoke([node, "-e", script], request=json.dumps([message.hex(), transcript.hex()]).encode())
    for key in keys:
        jwk = key.pop("jwk")
        key.update({name: bytes.fromhex(value) for name, value in key.items()})
        key["n"] = unb64(jwk["n"])
        key["e"] = int.from_bytes(unb64(jwk["e"]), "big")
        key["d"] = int.from_bytes(unb64(jwk["d"]), "big")
    p, q = int(p), int(q)
    n = p * q
    assert n.bit_length() == 2049
    odd = {"n": n.to_bytes(257, "big"), "e": 65537, "d": pow(65537, -1, (p - 1) * (q - 1))}
    return keys, odd


def expect_key(result, key):
    assert result["tag"] == "Some"
    public, = result["values"]
    assert public["tag"] == "Public"
    encoded, exponent = public["values"]
    assert raw(encoded) == key["n"] and exponent == key["e"]


def check(host, keys, odd):
    for key in keys:
        modulus, exponent = key["n"], key["e"]
        assert call(host, "pkcs", modulus, exponent, message, key["v15"]) is True
        assert call(host, "pss", modulus, exponent, message, key["pss"]) is True
        expect_key(call(host, "spki", key["spki"]), key)
        expect_key(call(host, "pkcs1_key", key["pkcs1"]), key)

        for signature in (key["pss"][:-1], key["pss"] + b"x", key["wrongSalt"], key["wrongHash"], modulus, bytes(len(modulus))):
            assert call(host, "pss", modulus, exponent, message, signature) is False
        for candidate, e in ((b"\x00" + modulus, exponent), (modulus[:-1] + bytes(1), exponent),
                             (modulus, 0), (modulus, 2), (modulus, 1 << 32), (modulus[1:], exponent)):
            assert call(host, "pss", candidate, e, message, key["pss"]) is False
        assert call(host, "pkcs", modulus, exponent, message + b"x", key["v15"]) is False
        assert call(host, "pss", modulus, exponent, message + b"x", key["pss"]) is False
        assert call(host, "pkcs", modulus, exponent, message, key["pss"]) is False
        assert call(host, "pss", modulus, exponent, message, key["v15"]) is False

        encoded = pkcs1_block(message, len(modulus))
        assert raw_sign(key, encoded) == key["v15"]
        for index in (1, 2, len(encoded) - 52, len(encoded) - 1):
            broken = encoded[:index] + bytes([encoded[index] ^ 1]) + encoded[index + 1:]
            assert call(host, "pkcs", modulus, exponent, message, raw_sign(key, broken)) is False
        encoded = pss_block(message, bytes(range(32)), len(modulus) * 8 - 1)
        assert call(host, "pss", modulus, exponent, message, raw_sign(key, encoded)) is True
        for index in (0, 63, len(encoded) - 33, len(encoded) - 1):
            broken = encoded[:index] + bytes([encoded[index] ^ 1]) + encoded[index + 1:]
            assert call(host, "pss", modulus, exponent, message, raw_sign(key, broken)) is False

        pkcs = key["pkcs1"]
        for malformed in (key["spki"] + b"x", key["spki"][:-1], tlv(48, tlv(48, rsa_oid) + tlv(3, b"\x00" + pkcs)),
                          tlv(48, tlv(48, rsa_oid + null) + tlv(3, b"\x01" + pkcs))):
            assert call(host, "spki", malformed) == "None"
        for malformed in (pkcs + b"x", pkcs[:-1], tlv(48, tlv(2, modulus) + integer(exponent)),
                          tlv(48, tlv(2, bytes(2) + modulus) + integer(exponent))):
            assert call(host, "pkcs1_key", malformed) == "None"

    em = b"\x00" + pss_block(message, bytes(range(32)), 2048)
    assert call(host, "pss", odd["n"], odd["e"], message, raw_sign(odd, em)) is True
    oversized = b"\x01" + bytes(255) + b"\xbc"
    assert call(host, "pss", odd["n"], odd["e"], message, raw_sign(odd, oversized)) is False

    ca, leaf = keys
    root = signed_certificate(ca, ca, b"Test Root", b"Test Root", v3=False)
    cert = signed_certificate(leaf, ca, b"Test Root", b"example.test")
    expect_key(call(host, "certificate_key", root), ca)
    expect_key(call(host, "certificate_key", cert), leaf)
    assert call(host, "certificate_signature", cert, root) is True
    bare_algorithm = signature_algorithm(b"")
    no_parameters = signed_certificate(leaf, ca, b"Test Root", b"example.test", bare_algorithm, bare_algorithm)
    assert call(host, "certificate_signature", no_parameters, root) is True
    mismatch = signed_certificate(leaf, ca, b"Test Root", b"example.test", inner=bare_algorithm)
    assert call(host, "certificate_signature", mismatch, root) is False
    assert call(host, "certificate_signature", cert, cert) is False
    for broken in (cert[:-1], cert + b"x", cert[:-1] + bytes([cert[-1] ^ 1])):
        assert call(host, "certificate_signature", broken, root) is False

    for peer, role in (("server", True), ("client", False)):
        content = encoded_certificate_verify(leaf[peer])
        assert call(host, "tls", cert, transcript, content, role) is True
        assert call(host, "tls", cert, transcript, content, not role) is False
        assert call(host, "tls", root, transcript, content, role) is False
        assert call(host, "tls", cert, transcript[:-1], content, role) is False
        assert call(host, "tls", cert, bytes(32), content, role) is False
        for broken in (content + b"x", content[:-1], u16(0x0809) + content[2:], u16(0x0401) + content[2:],
                       encoded_certificate_verify(leaf["pss"]), b""):
            assert call(host, "tls", cert, transcript, broken, role) is False


source = """module probe layer app;
fn pkcs(modulus: String, exponent: Int, message: String, signature: String) -> Bool effects {} {
  return rsa.verify_pkcs1_sha256(modulus, exponent, message, signature);
}
fn pss(modulus: String, exponent: Int, message: String, signature: String) -> Bool effects {} {
  return rsa.verify_pss_sha256(modulus, exponent, message, signature);
}
fn pkcs1_key(value: String) -> Option<x509_rsa.Key> effects {} {
  return x509_rsa.read_pkcs1(value);
}
fn spki(value: String) -> Option<x509_rsa.Key> effects {} {
  return x509_rsa.read_spki(value);
}
fn certificate_key(value: String) -> Option<x509_rsa.Key> effects {} {
  return x509_rsa.read_certificate_key(value);
}
fn certificate_signature(value: String, issuer: String) -> Bool effects {} {
  return x509_rsa.verify_certificate_signature(value, issuer);
}
fn tls(certificate: String, digest: String, body: String, server: Bool) -> Bool effects {} {
  return tls13_auth.verify_rsae_sha256(certificate, digest, body, server);
}
"""


with tempfile.TemporaryDirectory(prefix="stdlib-rsa-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = {"stdlib": ["tls13_auth"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}}}
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "rsa.proof"
    count = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count
    windows = sys.platform == "win32"
    target = "x86_64-windows" if windows else "x86_64-linux"
    output = work / "products"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--out-dir", output,
           "--target", target, "--target", "wasm32-wasip3", "--target", "wasm32-browser")
    native = [str((output / (target + (".exe" if windows else ""))).resolve())]
    keys, odd = reference_keys()
    for host in (native, [wasmtime, "run", str((output / "wasm32-wasip3.wasm").resolve())],
                 [node, "standalone/tests/browser-command.mjs", str((output / "wasm32-browser.wasm").resolve())]):
        check(host, keys, odd)

print(f"RSA signatures, X.509 signatures and TLS CertificateVerify passed on three AOT targets ({count} audited obligations)")
