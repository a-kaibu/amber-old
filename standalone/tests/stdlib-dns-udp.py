from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
import subprocess
import sys
import tempfile
import time


amber, wasmtime, component = (str(Path(argument).resolve()) for argument in sys.argv[1:4])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
environment = {**os.environ, "PATH": ""}
target, suffix = ("x86_64-windows", ".exe") if sys.platform == "win32" else ("x86_64-linux", "")


def invoke(host, *args, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    process = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=360)
    if error is not None:
        assert process.returncode and error in process.stderr, (command, process)
        return None
    assert process.returncode == 0, (command, process.stdout[:600], process.stderr[:2500])
    return json.loads(process.stdout) if process.stdout else None


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def octets(data):
    return {"bytes": data.hex()}


def header(ident, flags, questions=1, answers=0):
    return struct.pack("!HHHHHH", ident, flags, questions, answers, 0, 0)


ident = 0xA1B2
name = b"\x07ExAMPle\x03COM\x00"
question = b"\x07example\x03com\x00" + struct.pack("!HH", 1, 1)
query = header(ident, 0x0100) + name + struct.pack("!HH", 1, 1)
answer = b"\xc0\x0c" + struct.pack("!HHIH", 1, 1, 300, 4) + b"\xc0\x00\x02\x01"
response = header(ident, 0x8180, answers=1) + question + answer
truncated = header(ident, 0x8380, answers=1) + question + answer[:4]


def request(ident=ident, timeout_ms=500, name=name):
    return json.dumps({
        "function": "dns_udp.exchange",
        "args": [7, ident, octets(name), 1, 1, True, timeout_ms],
        "trace": True,
    }).encode()


def frame(packet):
    return struct.pack("!H", len(packet)) + packet


def udp_peer(server, packet, other_source):
    received, origin = server.recvfrom(65508)
    assert received == query, received
    if other_source:
        with socket.socket(type=socket.SOCK_DGRAM) as other:
            other.sendto(truncated, origin)
        time.sleep(0.025)
    if packet is not None:
        assert server.sendto(packet, origin) == len(packet)


def tcp_peer(server):
    conn, _ = server.accept()
    with conn:
        conn.settimeout(5)
        expected = frame(query)
        received = bytearray()
        while len(received) < len(expected):
            part = conn.recv(len(expected) - len(received))
            assert part, received
            received.extend(part)
        assert received == expected, received
        conn.sendall(frame(response))
        assert conn.recv(1) == b"", "client left the DNS TCP stream open"


def exchange(host, network, tcp, packet, fallback=False, other_source=False):
    with (
        socket.socket() as stream,
        socket.socket(type=socket.SOCK_DGRAM) as datagram,
        ThreadPoolExecutor(2) as executor,
    ):
        stream.bind(("127.0.0.1", 0))
        stream.listen(1)
        stream.settimeout(8)
        datagram.bind(stream.getsockname())
        datagram.settimeout(8)
        address = "%s:%s" % stream.getsockname()
        network.write_text(json.dumps({"datagrams": [{"id": 7, "address": address}]}), encoding="utf-8")
        tcp.write_text(json.dumps({"endpoints": [{"id": 7, "address": address}], "timeout_ms": 700}), encoding="utf-8")
        udp_job = executor.submit(udp_peer, datagram, packet, other_source)
        tcp_job = executor.submit(tcp_peer, stream) if fallback else None
        result = invoke(host, "--network", network, "--tcp", tcp, request=request())
        udp_job.result(timeout=5)
        if tcp_job:
            tcp_job.result(timeout=5)
    network.unlink()
    tcp.unlink()
    assert result["network"] == "udp"
    observed = "None" if packet is None else tag("Some", octets(packet))
    assert result["trace"][0] == {
        "call": "sim.udp_exchange",
        "arguments": [7, {"length": len(query), "sha256": hashlib.sha256(query).hexdigest()}, 500],
        "value": observed,
    }, result
    if fallback:
        assert result["trace"][1]["call"] == "sim.tcp_connect"
        assert result["trace"][-1]["call"] == "sim.tcp_close"
    else:
        assert len(result["trace"]) == 1, result
    return result


with tempfile.TemporaryDirectory(prefix="stdlib-dns-udp-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["dns_udp"], "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Udp", "Tcp"]}},
    }), encoding="utf-8")
    (project / "probe.amber").write_text("""module probe layer app;
fn bounded(endpoint: Int, data: String, timeout: Int) -> Bool effects { Udp }
  ensures result;
{
  return match (udp.exchange(endpoint, data, timeout)) {
    Some(reply) => text.length(reply) <= 65507,
    None => true,
  };
}
""", encoding="utf-8")
    proof, cache = work / "dns-udp.proof", work / "cache"
    count = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count
    executable, guest = work / f"client{suffix}", work / "client.component.wasm"
    build = ("build", project, "--aot", "--entry", "dns_udp.exchange", "--cache", cache, "--target")
    invoke(native, *build, target, "-o", executable)
    invoke(wasi, *build, "wasm32-wasip3", "-o", guest)
    assert b"amber-ir-v1" not in executable.read_bytes()
    guest_bytes = guest.read_bytes()
    assert b"wasi:sockets" in guest_bytes and b"amber-ir-v1" not in guest_bytes

    local = [str(executable.resolve())]
    replay_wasi = [wasmtime, "run", "--dir", ".", guest.as_posix()]
    live_wasi = [wasmtime, "run", "--dir", ".", "-S", "inherit-network=y", guest.as_posix()]
    network, tcp = work / "network.json", work / "tcp.json"
    for index, host in enumerate((local, live_wasi)):
        assert exchange(host, network, tcp, response, other_source=True)["result"] == tag("Ok", octets(response))
        observed = exchange(host, network, tcp, truncated, fallback=True)
        assert observed["result"] == tag("Ok", octets(response))
        record = work / f"exchange-{index}.json"
        record.write_text(json.dumps(observed), encoding="utf-8")
        for replay in (local, replay_wasi):
            assert invoke(replay, "--replay", record, request=request()) == observed
            invoke(replay, "--replay", record, request=request(ident + 1), error=b"E_REPLAY_NETWORK")
            invoke(replay, "--replay", record, request=request(timeout_ms=499), error=b"E_REPLAY_NETWORK")

        forged = header(ident + 1, 0x8380, answers=1) + question
        wrong_name = header(ident, 0x8380) + question.replace(b"example", b"examplf")
        missing_question = header(ident, 0x8382, questions=0)
        for packet in (forged, wrong_name, missing_question):
            assert exchange(host, network, tcp, packet)["result"] == tag("Err", "MismatchedResponse")
        assert exchange(host, network, tcp, None)["result"] == tag("Err", "Unavailable")
    for host in (local, replay_wasi):
        invalid = invoke(host, request=request(name=b"\x03ab"))
        assert invalid["result"] == tag("Err", "InvalidQuery") and invalid["trace"] == []
        assert invoke(host, request=request())["result"] == tag("Err", "Unavailable")
    print(f"verified {count} obligations, DNS datagrams, TCP fallback and cross-host replay")
