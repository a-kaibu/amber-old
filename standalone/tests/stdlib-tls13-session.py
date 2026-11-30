import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}


def invoke(host, *args, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=420)
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *values):
    args = [{"bytes": value.hex()} if isinstance(value, bytes) else value for value in values]
    data = json.dumps({"function": f"probe.{name}", "args": args}).encode()
    return invoke(host, request=data)


def raw(value):
    return bytes.fromhex(value["bytes"]) if isinstance(value, dict) else value.encode()


def fields(result, tag):
    assert result["tag"] == tag, result
    return result["values"]


def take(connection, size):
    data = bytearray()
    while len(data) < size:
        part = connection.recv(size - len(data))
        assert part, "EOF before authenticated close_notify"
        data.extend(part)
    return bytes(data)


def wire(connection):
    header = take(connection, 5)
    return header + take(connection, int.from_bytes(header[3:], "big"))


# A test-only boundary allows the socket harness to drive each AOT entry independently.
source = """module probe layer app;
enum ClientSnapshot {
  Hello(String, String, Bool, String, String),
  Flight(String, Bool, String, String, String, String, String, String, Int, String)
}
enum ConnectionSnapshot { Open(String, String, String, String, Int, Int, String) }
enum Start { Outbound(ClientSnapshot, String), Invalid }
enum Step { More(ClientSnapshot), Ready(ConnectionSnapshot, String), Rejected }
enum Write { Outbound(ConnectionSnapshot, String), Failed }
enum Read { Data(ConnectionSnapshot, String), Control(ConnectionSnapshot), CloseReply(String), Failed }

private fn snapshot_client(client: tls13_session.Client) -> ClientSnapshot effects {} {
  return match (client) {
    ServerHello(key, pin, sni, hello, pending) => ClientSnapshot.Hello(key, pin, sni, hello, pending),
    ServerFlight(pin, sni, prefix, handshake, outgoing, incoming, key, iv, sequence, pending) =>
      ClientSnapshot.Flight(pin, sni, prefix, handshake, outgoing, incoming, key, iv, sequence, pending),
  };
}
private fn live_client(snap: ClientSnapshot) -> tls13_session.Client effects {} {
  return match (snap) {
    Hello(key, pin, sni, hello, pending) => tls13_session.Client.ServerHello(key, pin, sni, hello, pending),
    Flight(pin, sni, prefix, handshake, outgoing, incoming, key, iv, sequence, pending) =>
      tls13_session.Client.ServerFlight(pin, sni, prefix, handshake, outgoing, incoming, key, iv, sequence, pending),
  };
}
private fn snapshot_connection(connection: tls13_session.Connection) -> ConnectionSnapshot effects {} {
  return match (connection) {
    Traffic(sk, si, rk, ri, sw, rw, pending) => ConnectionSnapshot.Open(sk, si, rk, ri, sw, rw, pending),
  };
}
private fn live_connection(snap: ConnectionSnapshot) -> tls13_session.Connection effects {} {
  return match (snap) {
    Open(sk, si, rk, ri, sw, rw, pending) => tls13_session.Connection.Traffic(sk, si, rk, ri, sw, rw, pending),
  };
}

fn start(key: String, random: String, id: String, pin: String) -> Start effects {} {
  return match (tls13_session.start(key, random, id, "example.test", pin)) {
    Initial(client, record) => Start.Outbound(snapshot_client(client), record),
    Invalid => Start.Invalid,
  };
}
fn step(snap: ClientSnapshot, wire: String) -> Step effects {} {
  return match (tls13_session.handshake_step(live_client(snap), wire)) {
    Reading(client) => Step.More(snapshot_client(client)),
    Connected(connection, response) => Step.Ready(snapshot_connection(connection), response),
    Rejected => Step.Rejected,
  };
}
fn send(snap: ConnectionSnapshot, value: String) -> Write effects {} {
  return match (tls13_session.send(live_connection(snap), value)) {
    Sent(connection, record) => Write.Outbound(snapshot_connection(connection), record),
    Failed => Write.Failed,
  };
}
fn receive(snap: ConnectionSnapshot, value: String) -> Read effects {} {
  return match (tls13_session.receive(live_connection(snap), value)) {
    Data(connection, data) => Read.Data(snapshot_connection(connection), data),
    Control(connection) => Read.Control(snapshot_connection(connection)),
    Closed(response) => Read.CloseReply(response),
    Failed => Read.Failed,
  };
}
fn read(data: String, first: Int, limit: Int) -> tls13_session.Wire effects {} {
  return tls13_session.read_record(data, first, limit);
}
"""


# Use an independently implemented TLS peer. The noncritical extension makes Certificate
# span TLS records, without changing the fixture's RSA public key or its pin.
peer_script = """
const crypto = require("node:crypto");
const tls = require("node:tls");
const {privateKey, publicKey} = crypto.generateKeyPairSync("rsa", {modulusLength: 2048});
function tlv(tag, value) {
    const width = value.length;
    const length = width < 128 ? [width] : width < 256 ? [129, width] : [130, width >> 8, width & 255];
    return Buffer.concat([Buffer.from([tag, ...length]), value]);
}
const seq = (...values) => tlv(48, Buffer.concat(values));
const asn = value => Buffer.from(value, "hex");
const algorithm = asn("300d06092a864886f70d01010b0500");
const version = asn("a003020102");
const name = seq(tlv(49, seq(asn("0603550403"), tlv(12, Buffer.from("example.test")))));
const validity = seq(tlv(23, Buffer.from("250101000000Z")), tlv(23, Buffer.from("450101000000Z")));
const extension = seq(asn("06032a0304"), tlv(4, tlv(4, Buffer.alloc(16500, 65))));
const tbs = seq(version, asn("020101"), algorithm, name, validity, name,
    publicKey.export({type: "spki", format: "der"}), tlv(163, seq(extension)));
const signature = crypto.sign("sha256", tbs, privateKey);
const der = seq(tbs, algorithm, tlv(3, Buffer.concat([Buffer.from([0]), signature])));
const cert = "-----BEGIN CERTIFICATE-----\\n" + der.toString("base64").match(/.{1,64}/g).join("\\n") +
    "\\n-----END CERTIFICATE-----\\n";
const server = tls.createServer({
    key: privateKey.export({type: "pkcs8", format: "pem"}), cert, sigalgs: "rsa_pss_rsae_sha256",
    minVersion: "TLSv1.3", maxVersion: "TLSv1.3", ecdhCurve: "X25519", ciphers: "TLS_CHACHA20_POLY1305_SHA256",
}, socket => {
    let total = 0;
    socket.on("data", data => {
        total += data.length;
        socket.write(data);
        if (total >= 20) socket.end();
    });
    socket.on("error", () => {});
});
server.on("tlsClientError", () => {});
server.listen(0, "127.0.0.1", () => console.log(JSON.stringify({
    port: server.address().port,
    pin: crypto.createHash("sha256").update(der).digest("hex"),
})));
process.stdin.on("end", () => { server.close(); process.exit(0); });
process.stdin.resume();
"""


def exchange(host, port, pin):
    key, random, identifier = os.urandom(32), os.urandom(32), os.urandom(32)
    snap, hello = fields(call(host, "start", key, random, identifier, pin), "Outbound")
    invalid_pin = bytes([pin[0] ^ 1]) + pin[1:]
    wrong, same = fields(call(host, "start", key, random, identifier, invalid_pin), "Outbound")
    assert hello == same
    assert call(host, "start", key, random, identifier, pin[:-1]) == "Invalid"
    with socket.create_connection(("127.0.0.1", port), timeout=25) as connection:
        connection.sendall(raw(hello))
        first = wire(connection)
        assert first[:3] == b"\x16\x03\x03"
        for part in (first[5:7], first[7:]):
            record = b"\x16\x03\x03" + len(part).to_bytes(2, "big") + part
            snap, = fields(call(host, "step", snap, record), "More")
            wrong, = fields(call(host, "step", wrong, record), "More")

        encrypted = 0
        for _ in range(12):
            record = wire(connection)
            parsed = call(host, "read", b"xx" + record, 2, 2 + len(record))
            copied, end = fields(parsed, "Frame")
            assert raw(copied) == record and end == len(record) + 2
            assert call(host, "read", record, 0, len(record) - 1) == "Pending"
            if record[0] == 23:
                encrypted += 1
            advanced = call(host, "step", snap, record)
            rejected = call(host, "step", wrong, record)
            if advanced["tag"] == "Ready":
                assert rejected == "Rejected"
                connected, finished = fields(advanced, "Ready")
                assert encrypted >= 2
                connection.sendall(raw(finished))
                break
            snap, = fields(advanced, "More")
            wrong, = fields(rejected, "More")
        else:
            raise AssertionError("server flight did not produce a connection")

        expected = b"0123456789"
        connected, first = fields(call(host, "send", connected, expected), "Outbound")
        connected, second = fields(call(host, "send", connected, expected), "Outbound")
        assert first != second
        connection.sendall(raw(first) + raw(second))
        data = b""
        for index in range(20):
            record = wire(connection)
            if index == 0:
                bad = record[:-1] + bytes([record[-1] ^ 1])
                assert call(host, "receive", connected, bad) == "Failed"
            event = call(host, "receive", connected, record)
            if event["tag"] == "CloseReply":
                reply, = fields(event, "CloseReply")
                connection.sendall(raw(reply))
                assert data == expected * 2
                return
            if event["tag"] == "Control":
                connected, = fields(event, "Control")
            else:
                connected, content = fields(event, "Data")
                data += raw(content)
            if index == 0:
                assert call(host, "receive", connected, record) == "Failed"
        raise AssertionError("the peer did not close")


with tempfile.TemporaryDirectory(prefix="stdlib-tls13-session-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = {"stdlib": ["tls13_session"], "layers": {"app": {"depends_on": ["stdlib"], "effects": []}}}
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "proof-cache"
    proof = work / "session.proof"
    count = invoke([amber], "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count

    windows = sys.platform == "win32"
    target = "x86_64-windows" if windows else "x86_64-linux"
    output = work / "products"
    invoke([amber], "build", project, "--cache", cache, "--aot", "--out-dir", output,
           "--target", target, "--target", "wasm32-wasip3", "--target", "wasm32-browser")
    native = [str((output / (target + (".exe" if windows else ""))).resolve())]
    hosts = (native, [wasmtime, "run", str((output / "wasm32-wasip3.wasm").resolve())],
             [node, "standalone/tests/browser-command.mjs", str((output / "wasm32-browser.wasm").resolve())])
    real_node = json.loads(subprocess.check_output([node, "-p", "JSON.stringify(process.execPath)"], env=environment))
    peer = subprocess.Popen([real_node, "-e", peer_script], stdin=subprocess.PIPE,
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=environment)
    try:
        addr = json.loads(peer.stdout.readline())
        for host in hosts:
            exchange(host, addr["port"], bytes.fromhex(addr["pin"]))
    finally:
        _, stderr = peer.communicate(input="", timeout=10)
        assert peer.returncode == 0, stderr

print(f"Pinned TLS 1.3 sessions exchanged data with Node on three AOT targets ({count} audited obligations)")
