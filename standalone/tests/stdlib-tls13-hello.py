import hashlib
import hmac
import json
import os
from pathlib import Path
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
        return result["values"][0]
    return result


def raw(wire):
    return bytes.fromhex(wire["bytes"]) if isinstance(wire, dict) else wire.encode()


def u16(number):
    return number.to_bytes(2, "big")


def vector16(data):
    return u16(len(data)) + data


def extension(number, data):
    return u16(number) + vector16(data)


def frame(kind, body):
    return bytes([kind]) + len(body).to_bytes(3, "big") + body


def client_message(random, session, suites, extensions, compression=b"\x01\x00"):
    body = b"\x03\x03" + random + bytes([len(session)]) + session
    body += vector16(suites) + compression + vector16(extensions)
    return frame(1, body)


def server_message(random, session, suite, extensions, compression=0):
    body = b"\x03\x03" + random + bytes([len(session)]) + session
    body += u16(suite) + bytes([compression]) + vector16(extensions)
    return frame(2, body)


# RFC 8448 Section 3 uses TLS_AES_128_GCM_SHA256. These are handshake bytes, with no record headers.
rfc_client = bytes.fromhex("""
01 00 00 c0 03 03 cb 34 ec b1 e7 81 63 ba 1c 38 c6 da cb 19 6a 6d ff a2
1a 8d 99 12 ec 18 a2 ef 62 83 02 4d ec e7 00 00 06 13 01 13 03 13 02 01
00 00 91 00 00 00 0b 00 09 00 00 06 73 65 72 76 65 72 ff 01 00 01 00 00
0a 00 14 00 12 00 1d 00 17 00 18 00 19 01 00 01 01 01 02 01 03 01 04 00
23 00 00 00 33 00 26 00 24 00 1d 00 20 99 38 1d e5 60 e4 bd 43 d2 3d 8e
43 5a 7d ba fe b3 c0 6e 51 c1 3c ae 4d 54 13 69 1e 52 9a af 2c 00 2b 00
03 02 03 04 00 0d 00 20 00 1e 04 03 05 03 06 03 02 03 08 04 08 05 08 06
04 01 05 01 06 01 02 01 04 02 05 02 06 02 02 02 00 2d 00 02 01 01 00 1c
00 02 40 01
""")
rfc_server = bytes.fromhex("""
02 00 00 56 03 03 a6 af 06 a4 12 18 60 dc 5e 6e 60 24 9c d3 4c 95 93 0c
8a c5 cb 14 34 da c1 55 77 2e d3 e2 69 28 00 13 01 00 00 2e 00 33 00 24
00 1d 00 20 c9 82 88 76 11 20 95 fe 66 76 2b db f7 c6 72 e1 56 d6 cc 25
3b 83 3d f1 dd 69 b1 b0 4e 75 1f 0f 00 2b 00 02 03 04
""")
secret = bytes.fromhex("49af42ba7f7994852d713ef2784bcbcaa7911de26adc5642cb634540e7ea5005")
prefix = bytes.fromhex("001d0020")
client_share = prefix + bytes.fromhex("99381de560e4bd43d23d8e435a7dbafeb3c06e51c13cae4d5413691e529aaf2c")
server_share = prefix + bytes.fromhex("c9828876112095fe66762bdbf7c672e156d6cc253b833df1dd69b1b04e751f0f")
hs_secret = bytes.fromhex("1dc826e93606aa6fdc0aadc12f741b01046aa6b99f691ed221a9f0ca043fbeac")
transcript = bytes.fromhex("860c06edc07858ee8e78f0e7428c58edd6b43f2ca3e6e95f02ed063cf0e1cad8")
c_traffic = bytes.fromhex("b3eddb126e067f35a780b3abf45e2d8f3b1a950738f52e9600746a0e27a55a21")
s_traffic = bytes.fromhex("b67b7d690cc16c4e75e54213cb2d37b4e9c912bcded9105d42befd59d391ad38")
retry_random = bytes.fromhex("cf21ad74e59a6111be1d8c021e65b891c2a211167abb8c5e079e09e2c8a8339c")


def expected_traffic(label, digest):
    name = b"tls13 " + label
    info = u16(32) + bytes([len(name)]) + name + bytes([len(digest)]) + digest
    return hmac.digest(hs_secret, info + bytes([1]), "sha256")


def check_selection(selection, suite, session, random):
    assert selection["tag"] == "Selected"
    number, echoed, entropy, share = selection["values"]
    assert number == suite and raw(echoed) == session and raw(entropy) == random and raw(share) == server_share


def check_negotiation(selection, suite, client, server):
    assert selection["tag"] == "Negotiated"
    number, digest, hs, c, s = selection["values"]
    digest = raw(digest)
    assert number == suite and raw(hs) == hs_secret
    assert digest == hashlib.sha256(client + server).digest()
    assert raw(c) == expected_traffic(b"c hs traffic", digest)
    assert raw(s) == expected_traffic(b"s hs traffic", digest)


random = bytes(range(32))
session = bytes(range(32, 64))
server_random = bytes(range(64, 96))
host_name = b"Example.test"
versions = extension(43, b"\x02\x03\x04")
groups = extension(10, vector16(u16(29)))
signatures = extension(13, vector16(bytes.fromhex("0804040308070809")))
client_key = extension(51, vector16(client_share))
mandatory = versions + groups + signatures + client_key
server_version = extension(43, b"\x03\x04")
server_key = extension(51, server_share)
sni = extension(0, vector16(bytes([0]) + vector16(host_name)))
selected_suite = u16(4867)
generated = client_message(random, session, selected_suite, sni + mandatory)


def check(host):
    for size in (0, 1, 255, 256, 16384):
        body = (b"\x80\x00\xff" * ((size + 2) // 3))[:size]
        expected = frame(8, body)
        assert raw(call(host, "encode", 8, body)) == expected
        prefix_bytes = b"xx"
        stream = prefix_bytes + expected + frame(20, b"x")
        limit = len(prefix_bytes) + len(expected)
        message = call(host, "read", stream, len(prefix_bytes), len(stream))
        assert message["tag"] == "Message"
        kind, value, end = message["values"]
        assert kind == 8 and raw(value) == body and end == limit
        assert call(host, "read", stream, 2, limit - 1) == "Pending"
    assert call(host, "read", bytes.fromhex("01ffffff"), 0, 4) == "Pending"
    for start, end in ((-1, 0), (1, 0), (0, 4)):
        assert call(host, "read", b"x", start, end) == "Malformed"
    assert call(host, "encode", 256, b"") is None
    assert call(host, "encode", -1, b"") is None

    assert raw(call(host, "client", secret, random, session, host_name)) == generated
    assert raw(call(host, "client", secret, random, b"", b"")) == client_message(random, b"", selected_suite, mandatory)
    assert raw(call(host, "record", generated)) == b"\x16\x03\x01" + vector16(generated)
    assert raw(call(host, "record", rfc_client)) == b"\x16\x03\x01" + vector16(rfc_client)
    for invalid in (generated[:-1], generated + b"x", rfc_server, frame(1, bytes(16381))):
        assert call(host, "record", invalid) is None

    longest = b".".join((b"a" * 63, b"b" * 63, b"c" * 63, b"d" * 61))
    assert len(longest) == 253
    assert call(host, "client", secret, random, session, longest) is not None
    for name in (b"192.0.2.1", b"2001:db8::1", b"a..b", b"a-.", b"-a.b", b"a.-b", b"a.b.",
                 b"a_b", "例.jp".encode(), b"a" * 64, longest + b"d"):
        assert call(host, "client", secret, random, session, name) is None
    assert call(host, "client", secret[:-1], random, session, b"") is None
    assert call(host, "client", secret, random[:-1], session, b"") is None
    assert call(host, "client", secret, random, session + bytes(1), b"") is None

    check_selection(call(host, "server", rfc_server), 4865, b"", rfc_server[6:38])
    selected = call(host, "negotiate", secret, rfc_client, rfc_server)
    assert tuple(map(raw, selected["values"][1:])) == (transcript, hs_secret, c_traffic, s_traffic)
    check_negotiation(selected, 4865, rfc_client, rfc_server)

    for extensions in (server_version + server_key, server_key + server_version):
        server = server_message(server_random, session, 4867, extensions)
        check_selection(call(host, "server", server), 4867, session, server_random)
        check_negotiation(call(host, "negotiate", secret, generated, server), 4867, generated, server)

    server = server_message(server_random, session, 4867, server_version + server_key)
    for invalid in (server[:-1], server + b"x", b"\x01" + server[1:],
                    server_message(retry_random, session, 4867, server_version + server_key),
                    server_message(server_random, session, 4867, server_version + server_key, compression=1),
                    server_message(server_random, session, 4867, extension(43, b"\x03\x03") + server_key),
                    server_message(server_random, session, 4867, server_version + extension(51, prefix[:-1] + b"\x1f" + server_share[4:])),
                    server_message(server_random, session, 4867, server_version * 2 + server_key),
                    server_message(server_random, session, 4867, server_version + server_key + extension(41, bytes(2))),
                    server_message(server_random, session, 4866, server_version + server_key)):
        assert call(host, "server", invalid) is None
        assert call(host, "negotiate", secret, generated, invalid) is None
    for invalid in (server_message(server_random, b"other", 4867, server_version + server_key),
                    server_message(server_random, session, 4865, server_version + server_key),
                    server_message(server_random, session, 4867, server_version + extension(51, prefix + bytes(32)))):
        assert call(host, "server", invalid) is not None
        assert call(host, "negotiate", secret, generated, invalid) is None

    for extensions in (
        mandatory + versions, mandatory + extension(2570, b"") * 2, mandatory + extension(41, b""),
        mandatory + b"x", mandatory[7:], extension(43, b"\x02\x03\x03") + groups + signatures + client_key,
        versions + extension(10, vector16(u16(23))) + signatures + client_key,
        versions + groups + extension(13, bytes(2)) + client_key,
        versions + groups + signatures + extension(51, vector16(client_share[:-1] + b"x")),
    ):
        invalid = client_message(random, session, selected_suite, extensions)
        assert call(host, "negotiate", secret, invalid, server) is None
    for invalid in (generated + b"x", generated[:-1], client_message(random, session, b"\x13", mandatory),
                    client_message(random, session, selected_suite, mandatory, compression=b"\x01\x01")):
        assert call(host, "negotiate", secret, invalid, server) is None
    assert call(host, "negotiate", bytes(32), generated, server) is None

    extra = client_message(random, session, selected_suite, mandatory + extension(267, b"extra"))
    check_negotiation(call(host, "negotiate", secret, extra, server), 4867, extra, server)


source = """module probe layer app;
fn encode(kind: Int, body: String) -> Option<String> effects {} {
  return tls13_handshake.encode(kind, body);
}
fn read(data: String, first: Int, limit: Int) -> tls13_handshake.Frame effects {} {
  return tls13_handshake.read_at(data, first, limit);
}
fn client(key: String, random: String, session: String, host: String) -> Option<String> effects {} {
  return tls13_hello.client_hello(key, random, session, host);
}
fn record(message: String) -> Option<String> effects {} {
  return tls13_hello.client_record(message);
}
fn server(message: String) -> Option<tls13_hello.Server> effects {} {
  return tls13_hello.read_server(message);
}
fn negotiate(key: String, client: String, server: String) -> Option<tls13_hello.Handshake> effects {} {
  return tls13_hello.negotiate(key, client, server);
}
fn extensions(data: String, share: String) -> Bool effects {} {
  return tls13_extensions.offers(data, share);
}
"""


with tempfile.TemporaryDirectory(prefix="stdlib-tls13-hello-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = {"stdlib": ["tls13_hello"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}}}
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "hello.proof"
    count = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count

    windows = sys.platform == "win32"
    target = "x86_64-windows" if windows else "x86_64-linux"
    output = work / "products"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--out-dir", output,
           "--target", target, "--target", "wasm32-wasip3", "--target", "wasm32-browser")
    native = [str((output / (target + (".exe" if windows else ""))).resolve())]
    for host in (native, [wasmtime, "run", str((output / "wasm32-wasip3.wasm").resolve())],
                 [node, "standalone/tests/browser-command.mjs", str((output / "wasm32-browser.wasm").resolve())]):
        check(host)

    remaining = (65535 - len(mandatory)) // 4
    full = mandatory + b"".join(extension(kind, b"") for kind in range(32768, 32768 + remaining))
    assert len(full) == 65535
    assert call(native, "extensions", full, client_share) is True
    repeated = full[:-4] + extension(32768, b"")
    assert call(native, "extensions", repeated, client_share) is False

print(f"TLS 1.3 Hello parsing and negotiation passed on native, Preview 3 and browser AOT ({count} audited obligations)")
