from concurrent.futures import ThreadPoolExecutor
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
environment = {**os.environ, "PATH": ""}
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
target = "x86_64-windows" if sys.platform == "win32" else "x86_64-linux"
suffix = ".exe" if sys.platform == "win32" else ""


def invoke(host, *args, request=None, error=None):
    command = [*host, *(argument.as_posix() if isinstance(argument, Path) else argument for argument in args)]
    process = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=240)
    if error is not None:
        assert process.returncode != 0 and error in process.stderr, (command, process)
        return None
    assert process.returncode == 0, (command, process.stdout[:600], process.stderr[:2200])
    return json.loads(process.stdout) if process.stdout else None


def tag(name, *values):
    return {"tag": name, "values": list(values)}


def octets(data):
    return {"bytes": data.hex()}


def header(ident, flags, questions, answers=0):
    return struct.pack("!HHHHHH", ident, flags, questions, answers, 0, 0)


def frame(packet):
    return struct.pack("!H", len(packet)) + packet


ident = 0xA1B2
query_name = b"\x07ExAMPle\x03COM\x00"
reply_name = b"\x07example\x03com\x00"
query = frame(header(ident, 0x0100, 1) + query_name + struct.pack("!HH", 1, 1))
question = reply_name + struct.pack("!HH", 1, 1)
answer = b"\xc0\x0c" + struct.pack("!HHIH", 1, 1, 300, 4) + b"\xc0\x00\x02\x01"
response = header(ident, 0x8180, 1, 1) + question + answer
no_question_error = header(ident, 0x8182, 0)


def message(ident=ident, name=query_name):
    return json.dumps({
        "function": "dns_tcp.exchange",
        "args": [7, ident, octets(name), 1, 1, True],
        "trace": True,
    }).encode()


def served(listener, chunks):
    conn, _ = listener.accept()
    with conn:
        conn.settimeout(10)
        received = b""
        while len(received) < len(query):
            piece = conn.recv(len(query) - len(received))
            assert piece, received
            received += piece
        assert received == query, received
        for index, chunk in enumerate(chunks):
            if index:
                time.sleep(0.025)
            conn.sendall(chunk)
        transmitted = b"".join(chunks)
        if len(transmitted) < 2 or len(transmitted) < int.from_bytes(transmitted[:2], "big") + 2:
            conn.shutdown(socket.SHUT_WR)
        assert conn.recv(1) == b"", "client left the stream open or wrote another query"


def live(host, manifest, chunks):
    with socket.socket() as listener, ThreadPoolExecutor(1) as executor:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(20)
        address, port = listener.getsockname()
        manifest.write_text(json.dumps({
            "timeout_ms": 1500, "endpoints": [{"id": 7, "address": f"{address}:{port}"}],
        }), encoding="utf-8")
        pending = executor.submit(served, listener, chunks)
        result = invoke(host, "--tcp", manifest, request=message())
        pending.result(timeout=5)
    manifest.unlink()
    assert result["trace"][0]["call"] == "sim.tcp_connect"
    assert result["trace"][1]["call"] == "sim.tcp_write"
    assert result["trace"][1]["arguments"][1]["length"] == len(query)
    assert result["trace"][-1]["call"] == "sim.tcp_close" and result["trace"][-1]["value"]
    return result


with tempfile.TemporaryDirectory(prefix="stdlib-dns-tcp-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        json.dumps({"stdlib": ["dns_tcp"], "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Tcp"]}}}),
        encoding="utf-8",
    )
    (project / "probe.amber").write_text(
        "module probe layer app;\nfn ready() -> Bool effects {} { return true; }\n", encoding="utf-8",
    )
    proof, cache = work / "dns-tcp.proof", work / "cache"
    count = invoke(native, "certify", project, proof, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, proof)["certified"] == count
    executable, guest = work / f"client{suffix}", work / "client.component.wasm"
    build = ("build", project, "--aot", "--entry", "dns_tcp.exchange", "--cache", cache, "--target")
    invoke(native, *build, target, "-o", executable)
    invoke(wasi, *build, "wasm32-wasip3", "-o", guest)
    assert b"amber-ir-v1" not in executable.read_bytes()
    guest_bytes = guest.read_bytes()
    assert b"wasi:sockets" in guest_bytes and b"amber-ir-v1" not in guest_bytes

    local = [str(executable.resolve())]
    replay_wasi = [wasmtime, "run", "--dir", ".", guest.as_posix()]
    live_wasi = [wasmtime, "run", "--dir", ".", "-S", "inherit-network=y", guest.as_posix()]
    manifest = work / "tcp.json"
    examples = [
        (frame(no_question_error), tag("Ok", octets(no_question_error))),
        (frame(header(ident + 1, 0x8180, 1) + question), tag("Err", "MismatchedResponse")),
        (frame(header(ident, 0x0180, 1) + question), tag("Err", "MismatchedResponse")),
        (frame(header(ident, 0x8980, 1) + question), tag("Err", "MismatchedResponse")),
        (frame(header(ident, 0x8180, 1) + b"\x07examplf\x03com\x00" + struct.pack("!HH", 1, 1)),
         tag("Err", "MismatchedResponse")),
        (frame(header(ident, 0x8180, 1) + reply_name + struct.pack("!HH", 28, 1)),
         tag("Err", "MismatchedResponse")),
        (frame(header(ident, 0x8180, 1) + reply_name + struct.pack("!HH", 1, 3)),
         tag("Err", "MismatchedResponse")),
        (frame(header(ident, 0x8180, 0)), tag("Err", "MismatchedResponse")),
        (frame(header(ident, 0x8380, 1) + question), tag("Err", "TruncatedResponse")),
        (frame(response + b"\x00"), tag("Err", "MalformedResponse")),
        (b"\x00\x00", tag("Err", "MalformedResponse")),
        (frame(response)[:-1], tag("Err", "ReadFailed")),
    ]
    for index, host in enumerate((local, live_wasi)):
        data = frame(response)
        observed = live(host, manifest, [data[:1], data[1:9], data[9:23], data[23:]])
        assert observed["result"] == tag("Ok", octets(response))
        record = work / f"exchange-{index}.json"
        record.write_text(json.dumps(observed), encoding="utf-8")
        for replay in (local, replay_wasi):
            assert invoke(replay, "--replay", record, request=message()) == observed
            invoke(replay, "--replay", record, request=message(ident + 1), error=b"E_REPLAY_TCP")
        for payload, expected in examples:
            assert live(host, manifest, [payload])["result"] == expected
    for host in (local, replay_wasi):
        invalid = invoke(host, request=message(name=b"\x03ab"))
        assert invalid["result"] == tag("Err", "InvalidQuery") and invalid["trace"] == []
        assert invoke(host, request=message())["result"] == tag("Err", "ConnectFailed")
    print(f"verified {count} obligations, live DNS over TCP, response matching and cross-host replay")
