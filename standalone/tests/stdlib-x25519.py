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
    assert result["tag"] == "Some"
    return result["values"][0]


def raw(wire):
    return bytes.fromhex(wire["bytes"]) if isinstance(wire, dict) else wire.encode()


# RFC 7748 Sections 5.2 and 6.1.
vectors = [tuple(bytes.fromhex(hex_value) for hex_value in vector) for vector in (
    ("a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
     "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
     "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552"),
    ("4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
     "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
     "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957"),
)]
base = bytes([9]) + bytes(31)
alice = bytes.fromhex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a")
alice_public = bytes.fromhex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
bob = bytes.fromhex("5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb")
bob_public = bytes.fromhex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
shared = bytes.fromhex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742")
first = bytes.fromhex("422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079")
thousandth = bytes.fromhex("684cf59ba83309552800ef566f2f4d3c1c3887c49360e3875f2eb94d99532c51")
p = (1 << 255) - 19
prefix = bytes.fromhex("001d0020")

# RFC 8448 Section 3.
client = bytes.fromhex("49af42ba7f7994852d713ef2784bcbcaa7911de26adc5642cb634540e7ea5005")
client_entry = prefix + bytes.fromhex("99381de560e4bd43d23d8e435a7dbafeb3c06e51c13cae4d5413691e529aaf2c")
server = bytes.fromhex("b1580eeadf6dd589b8ef4f2d5652578cc810e9980191ec8d058308cea216a21e")
server_entry = prefix + bytes.fromhex("c9828876112095fe66762bdbf7c672e156d6cc253b833df1dd69b1b04e751f0f")
exchange = bytes.fromhex("8bd4054fb55b9d63fdfbacf9f04b9f0d35e6d63f537563efd46272900f89492d")
handshake = bytes.fromhex("1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac")
transcript = bytes.fromhex("860c06edc07858ee8e78f0e7428c58edd6b43f2ca3e6e95f02ed063cf0e1cad8")
client_traffic = bytes.fromhex("b3eddb126e067f35a780b3abf45e2d8f3b1a950738f52e9600746a0e27a55a21")
server_traffic = bytes.fromhex("b67b7d690cc16c4e75e54213cb2d37b4e9c912bcded9105d42befd59d391ad38")


def reference_cases():
    script = """
const { createPrivateKey, createPublicKey, diffieHellman } = require("node:crypto");
const pairs = JSON.parse(require("node:fs").readFileSync(0, "utf8"));
function key(hex) {
    const der = Buffer.from("302e020100300506032b656e04220420" + hex, "hex");
    return createPrivateKey({key: der, type: "pkcs8", format: "der"});
}
const results = pairs.map(([mine, theirs]) => {
    const privateKey = key(mine);
    const publicKey = createPublicKey(key(theirs));
    return [
        createPublicKey(privateKey).export({type: "spki", format: "der"}).subarray(-32).toString("hex"),
        publicKey.export({type: "spki", format: "der"}).subarray(-32).toString("hex"),
        diffieHellman({privateKey, publicKey}).toString("hex"),
    ];
});
console.log(JSON.stringify(results));
"""
    rng = random.Random(7748)
    pairs = [(rng.randbytes(32), rng.randbytes(32)) for _ in range(12)]
    request = json.dumps([[a.hex(), b.hex()] for a, b in pairs]).encode()
    expected = invoke([node, "-e", script], request=request)
    return [(a, b, *map(bytes.fromhex, values)) for (a, b), values in zip(pairs, expected, strict=True)]


def check(host, cases):
    for secret, coordinate, expected in vectors:
        assert raw(call(host, "multiply", secret, coordinate)) == expected
    assert raw(call(host, "multiply", base, base)) == first
    assert raw(call(host, "public", alice)) == alice_public
    assert raw(call(host, "public", bob)) == bob_public
    assert raw(call(host, "shared", alice, bob_public)) == shared
    assert raw(call(host, "shared", bob, alice_public)) == shared

    alias = bytes([alice[0] ^ 7]) + alice[1:31] + bytes([alice[31] ^ 192])
    assert raw(call(host, "public", alias)) == alice_public
    for coordinate in (p + 9, (1 << 255) + 9, (1 << 255) + p + 9):
        assert raw(call(host, "multiply", alice, coordinate.to_bytes(32, "little"))) == alice_public
    assert call(host, "multiply", alice[:-1], base) is None
    assert call(host, "multiply", alice, base + bytes(1)) is None
    assert call(host, "public", b"") is None
    for coordinate in (0, 1, p - 1, p, p + 1, 1 << 255):
        low_order = coordinate.to_bytes(32, "little")
        assert raw(call(host, "multiply", alice, low_order)) == bytes(32)
        assert call(host, "shared", alice, low_order) is None
        assert call(host, "exchange", alice, prefix + low_order) is None
        assert call(host, "handshake", alice, prefix + low_order) is None

    for private_a, private_b, public_a, public_b, agreement in cases:
        assert raw(call(host, "public", private_a)) == public_a
        assert raw(call(host, "shared", private_a, public_b)) == agreement
        assert raw(call(host, "shared", private_b, public_a)) == agreement
    assert raw(call(host, "share", client)) == client_entry
    assert raw(call(host, "share", server)) == server_entry
    assert raw(call(host, "read_share", client_entry)) == client_entry[4:]
    for secret, entry in ((server, client_entry), (client, server_entry)):
        assert raw(call(host, "exchange", secret, entry)) == exchange
        assert raw(call(host, "handshake", secret, entry)) == handshake

    traffic = call(host, "traffic", handshake, transcript)
    assert traffic["tag"] == "Secrets"
    assert tuple(map(raw, traffic["values"])) == (client_traffic, server_traffic)
    assert call(host, "traffic", handshake, transcript[:-1]) is None
    assert call(host, "traffic", handshake[:-1], transcript) is None
    for malformed in (b"", server_entry[:-1], server_entry + b"x", b"\x00\x17" + server_entry[2:],
                      b"\x00\x1d\x00\x1f" + server_entry[4:]):
        assert call(host, "read_share", malformed) is None
        assert call(host, "handshake", client, malformed) is None


source = """module probe layer app;

enum Iteration { Keys(String, String) }

fn multiply(key: String, peer: String) -> Option<String> effects {} {
  return x25519.multiply(key, peer);
}
fn public(key: String) -> Option<String> effects {} {
  return x25519.public_key(key);
}
fn shared(key: String, peer: String) -> Option<String> effects {} {
  return x25519.shared_secret(key, peer);
}
fn share(key: String) -> Option<String> effects {} {
  return tls13_kex.public_share(key);
}
fn read_share(entry: String) -> Option<String> effects {} {
  return tls13_kex.read_share(entry);
}
fn exchange(key: String, entry: String) -> Option<String> effects {} {
  return tls13_kex.shared_secret(key, entry);
}
fn handshake(key: String, entry: String) -> Option<String> effects {} {
  return tls13_kex.handshake_secret_no_psk(key, entry);
}
fn traffic(secret: String, transcript: String) -> Option<tls13_kex.HandshakeTraffic> effects {} {
  return tls13_kex.handshake_traffic(secret, transcript);
}

private fn walk(k: String, u: String, count: Int) -> Option<Iteration> effects {}
  decreases count + 615;
  requires count >= 0;
{
  let half = count / 2;
  return if (count == 0) { Option::<Iteration>.Some(Iteration.Keys(k, u)) }
  else { if (count == 1) {
    match (x25519.multiply(k, u)) {
      Some(next) => Option::<Iteration>.Some(Iteration.Keys(next, k)),
      None => Option::<Iteration>.None,
    }
  } else { match (walk(k, u, half)) {
    Some(next) => match (next) { Keys(next_key, next_peer) => walk(next_key, next_peer, count - half), },
    None => Option::<Iteration>.None,
  } } };
}
fn iterate(start: String, count: Int) -> Option<String> effects {}
  requires 0 <= count && count <= 1000;
{
  return match (walk(start, start, count)) {
    Some(last) => match (last) { Keys(key, peer) => Option::<String>.Some(key), },
    None => Option::<String>.None,
  };
}
"""


with tempfile.TemporaryDirectory(prefix="stdlib-x25519-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = {"stdlib": ["tls13_kex"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}}}
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "exchange.proof"
    count = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count

    windows = sys.platform == "win32"
    target = "x86_64-windows" if windows else "x86_64-linux"
    output = work / "products"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--out-dir", output,
           "--target", target, "--target", "wasm32-wasip3", "--target", "wasm32-browser")
    native = [str((output / (target + (".exe" if windows else ""))).resolve())]
    cases = reference_cases()
    for host in (native, [wasmtime, "run", str((output / "wasm32-wasip3.wasm").resolve())],
                 [node, "standalone/tests/browser-command.mjs", str((output / "wasm32-browser.wasm").resolve())]):
        check(host, cases)
    assert raw(call(native, "iterate", base, 1000)) == thousandth

print(f"X25519 and TLS 1.3 handshake secrets passed on native, Preview 3 and browser AOT ({count} audited obligations)")
