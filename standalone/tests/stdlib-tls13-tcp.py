from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time


amber, wasmtime, component, node = (str(Path(arg).resolve()) for arg in sys.argv[1:5])
environment = {**os.environ, "PATH": ""}
wasi = [wasmtime, "run", "--dir", ".", component]
source = """module probe layer app;

enum Reply { Echo(String), Closed, Failed(tls13_tcp.Error) }

private fn expect_close(connection: tls13_tcp.Connection, echoed: String) -> Reply effects {Tcp} {
  return match (tls13_tcp.receive(connection, 32)) {
    Data(next, extra) => abort_extra(next),
    Closed => Reply.Echo(echoed),
    Failed(error) => Reply.Failed(error),
  };
}

private fn abort_extra(connection: tls13_tcp.Connection) -> Reply effects {Tcp} {
  let closed = tls13_tcp.abort(connection);
  return Reply.Failed(tls13_tcp.Error.Verify);
}

private fn response(connection: tls13_tcp.Connection) -> Reply effects {Tcp} {
  return match (tls13_tcp.receive(connection, 32)) {
    Data(next, echoed) => expect_close(next, echoed),
    Closed => Reply.Closed,
    Failed(error) => Reply.Failed(error),
  };
}

fn exchange(pin: String, request: String, budget: Int) -> Reply effects {Tcp, Entropy}
  requires 1 <= budget && budget <= 512;
{
  return match (tls13_tcp.connect(7, "example.test", pin, budget)) {
    Ready(connection) => match (tls13_tcp.send(connection, request)) {
      Ready(written) => response(written),
      Failed(error) => Reply.Failed(error),
    },
    Failed(error) => Reply.Failed(error),
  };
}
"""


def invoke(host, *args, request=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in args)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=600)
    assert result.returncode == 0, (command, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def move_bytes(source, target):
    while data := source.recv(32768):
        target.sendall(data)
    target.shutdown(socket.SHUT_WR)


def serve(listener, server):
    with listener.accept()[0] as client, socket.create_connection(server, timeout=25) as remote:
        client.settimeout(25)
        with ThreadPoolExecutor(1) as executor:
            upload = executor.submit(move_bytes, client, remote)
            try:
                # Let read_exact observe a partial ServerHello header before forwarding the rest.
                first = remote.recv(2)
                client.sendall(first)
                time.sleep(0.2)
                move_bytes(remote, client)
            except (ConnectionAbortedError, ConnectionResetError, BrokenPipeError):
                pass
            finally:
                try:
                    upload.result(timeout=25)
                except (ConnectionAbortedError, ConnectionResetError, BrokenPipeError):
                    pass


def write_manifest(path, endpoint):
    ip, port = endpoint
    path.write_text(json.dumps({"timeout_ms": 15000, "endpoints": [
        {"id": 7, "address": f"{ip}:{port}"}
    ]}), encoding="utf-8")


@contextmanager
def fragmented_endpoint(server, manifest):
    with socket.socket() as listener, ThreadPoolExecutor(1) as executor:
        listener.bind(("127.0.0.1", 0))
        listener.listen(1)
        listener.settimeout(20)
        write_manifest(manifest, listener.getsockname())
        task = executor.submit(serve, listener, server)
        yield
        task.result(timeout=30)


def request(pin, budget=32):
    payload = "0123456789abcdefghij"
    return json.dumps({"function": "probe.exchange", "args": [pin, payload, budget], "trace": True}).encode()


def failure(report, reason):
    assert report["result"] == {"tag": "Failed", "values": [reason]}, report["result"]


def check_exchanges(native, guest, work):
    live_wasi = [wasmtime, "run", "--dir", ".", "-S", "inherit-network=y", guest]
    replay_wasi = [wasmtime, "run", "--dir", ".", guest]
    real_node = json.loads(subprocess.check_output([node, "-p", "JSON.stringify(process.execPath)"], env=environment))
    fixture = Path(__file__).with_name("tls13-peer.cjs").resolve()
    peer = subprocess.Popen([real_node, fixture], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True, env=environment)
    try:
        addr = json.loads(peer.stdout.readline())
        server = ("127.0.0.1", addr["port"])
        pin = {"bytes": addr["pin"]}
        wrong_pin = {"bytes": ("00" if addr["pin"].startswith("01") else "01") + addr["pin"][2:]}
        manifest = work / "tcp.json"
        replay = work / "trace.json"
        for live, offline in ((native, replay_wasi), (live_wasi, native)):
            failure(invoke(live, request=request(pin)), "Entropy")
            with fragmented_endpoint(server, manifest):
                report = invoke(live, "--tcp", manifest, "--system-random", "--record-entropy", request=request(pin))
            assert report["result"] == {"tag": "Echo", "values": ["0123456789abcdefghij"]}
            calls = report["trace"]
            first_read = next(event for event in calls if event["call"] == "sim.tcp_read")
            assert first_read["arguments"] == [7, 5]
            part = first_read["value"]["values"][0]
            assert len(bytes.fromhex(part["bytes"]) if isinstance(part, dict) else part.encode()) < 5
            assert calls[-1] == {"call": "sim.tcp_close", "arguments": [7], "value": True}
            replay.write_text(json.dumps(report), encoding="utf-8")
            assert invoke(offline, "--replay", replay, request=request(pin)) == report
            write_manifest(manifest, server)
            rejected = invoke(live, "--tcp", manifest, "--system-random", request=request(wrong_pin))
            failure(rejected, "Verify")
            assert rejected["trace"][0]["value"] == "redacted"
            failure(invoke(live, "--tcp", manifest, "--system-random", request=request(pin, 1)), "Budget")
    finally:
        _, stderr = peer.communicate(input="", timeout=10)
        assert peer.returncode == 0, stderr


with tempfile.TemporaryDirectory(prefix="stdlib-tls13-tcp-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    policy = {"stdlib": ["tls13_tcp"], "layers": {
        "app": {"depends_on": ["stdlib_io"], "effects": ["Tcp", "Entropy"]}
    }}
    (project / "policy.json").write_text(json.dumps(policy), encoding="utf-8")
    (project / "probe.amber").write_text(source, encoding="utf-8")
    cache = work / "cache"
    certificate = work / "tls.proof"
    count = invoke([amber], "certify", project, certificate, "--cache", cache)["proved"]
    assert count > 0 and invoke(wasi, "audit", project, certificate)["certified"] == count

    target = "x86_64-windows" if sys.platform == "win32" else "x86_64-linux"
    products = work / "products"
    invoke([amber], "build", project, "--aot", "--cache", cache, "--out-dir", products,
           "--target", target, "--target", "wasm32-wasip3")
    native = [str((products / (target + (".exe" if sys.platform == "win32" else ""))).resolve())]
    guest = str((products / "wasm32-wasip3.wasm").resolve())
    check_exchanges(native, guest, work)


print(f"Pinned TLS over TCP exchanged application data and replayed across Windows/Linux and Preview 3 ({count} obligations)")
