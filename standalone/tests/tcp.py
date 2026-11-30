import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile


parser = argparse.ArgumentParser()
parser.add_argument("amber", type=Path)
parser.add_argument("wasmtime", type=Path, nargs="?")
parser.add_argument("component", type=Path, nargs="?")
parser.add_argument("node", nargs="?")
parser.add_argument("--target", default="x86_64-windows" if os.name == "nt" else "x86_64-linux")
parser.add_argument("--interpreter-only", action="store_true")
options = parser.parse_args()
native = [str(options.amber.resolve())]
environment = {**os.environ, "PATH": ""}
request_bytes = b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n"


def invoke(command, request=None, error=None):
    args = [arg.as_posix() if isinstance(arg, Path) else arg for arg in command]
    result = subprocess.run(args, input=request, capture_output=True, env=environment, timeout=90)
    if error is not None:
        assert result.returncode != 0 and error.encode() in result.stderr, (args, result)
    else:
        assert result.returncode == 0, (args, result)
    return result.stdout


def read_request(listener, respond):
    conn, _ = listener.accept()
    with conn:
        conn.settimeout(10)
        request = b""
        while len(request) < len(request_bytes):
            piece = conn.recv(len(request_bytes) - len(request))
            assert piece, request
            request += piece
        assert request == request_bytes, request
        if respond:
            conn.sendall(b"\xff")
            conn.shutdown(socket.SHUT_WR)
        else:
            # Wait for the application's read deadline and its subsequent close.
            assert conn.recv(1) == b""


source = """module client layer app;
fn exchange(endpoint: Int, request: String) -> Option<String> effects { Tcp } {
  let connected = tcp.connect(endpoint);
  let duplicate = tcp.connect(endpoint);
  let written = tcp.write(endpoint, request);
  let invalid = tcp.read(endpoint, 0);
  let response = tcp.read(endpoint, 1);
  let eof = tcp.read(endpoint, 10);
  let again = tcp.read(endpoint, 1);
  let closed = tcp.close(endpoint);
  let after_close = tcp.read(endpoint, 1);
  return response;
}

fn bounded_read(endpoint: Int, limit: Int) -> Bool effects { Tcp }
  ensures result;
{
  return match (tcp.read(endpoint, limit)) {
    Some(bytes) => endpoint >= 0 && endpoint <= 4294967295 && text.length(bytes) <= limit,
    None => true,
  };
}

fn bounded_write(endpoint: Int, data: String) -> Bool effects { Tcp }
  ensures result;
{
  return match (tcp.write(endpoint, data)) {
    Some(count) => count >= 0 && count <= text.length(data),
    None => true,
  };
}

fn timeout(endpoint: Int, request: String) -> Option<String> effects { Tcp } {
  let connected = tcp.connect(endpoint);
  let written = tcp.write(endpoint, request);
  let response = tcp.read(endpoint, 1);
  let closed = tcp.close(endpoint);
  return response;
}
"""


def some(value):
    return {"tag": "Some", "values": [value]}


with tempfile.TemporaryDirectory(dir="build", prefix="tcp-") as temporary:
    work = Path(temporary).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "client.amber").write_text(source, encoding="utf-8")
    policy = project / "policy.json"
    policy.write_text('{"layers":{"app":{"depends_on":[],"effects":[]}}}', encoding="utf-8")
    invoke([*native, "check", project], error="does not allow Tcp")
    policy.write_text('{"layers":{"app":{"depends_on":[],"effects":["Tcp"]}}}', encoding="utf-8")
    proof = work / "proof.json"
    replay = work / "replay.json"
    manifest = work / "manifest.json"
    invoke([*native, "certify", project, proof])
    invoke([*native, "audit", project, proof])
    invoke([*native, "emit-go", project, work / "client.go"], error="E_GO_EFFECT")
    offline = []
    live = []
    wasi = None
    if options.component:
        wasmtime = str(options.wasmtime.resolve())
        component = str(options.component.resolve())
        wasi = [wasmtime, "run", "--dir", ".", component]
        wasi_live = [wasmtime, "run", "--dir", ".", "-S", "inherit-network=y", component]
        invoke([*wasi, "audit", project, proof])

    def cli(host):
        def call(function, endpoint, *flags, error=None):
            return invoke(
                [*host, "run", project, f"client.{function}", "--args", json.dumps([endpoint, request_bytes.decode()]), *flags],
                error=error,
            )
        return call

    def app(host):
        def call(function, endpoint, *flags, error=None):
            request = json.dumps({
                "function": f"client.{function}", "args": [endpoint, request_bytes.decode()], "trace": True
            }).encode()
            return invoke([*host, *flags], request, error)
        return call

    live.append(cli(native))
    offline.append(cli(native))
    if wasi:
        live.append(cli(wasi_live))
        offline.append(cli(wasi))
    if not options.interpreter_only:
        executable = work / ("client.exe" if os.name == "nt" else "client")
        flags = ["build", project, "--aot"]
        invoke([*native, *flags, "--target", options.target, "-o", executable])
        assert b"amber-ir-v1" not in executable.read_bytes()
        live.append(app([str(executable.resolve())]))
        offline.append(live[-1])
        if wasi:
            product = work / "client.component.wasm"
            invoke([*wasi, *flags, "--target", "wasm32-wasip3", "-o", product])
            assert b"wasi:sockets" in product.read_bytes() and b"amber-ir-v1" not in product.read_bytes()
            component = str(product.resolve())
            live.append(app([wasmtime, "run", "--dir", ".", "-S", "inherit-network=y", component]))
            offline.append(app([wasmtime, "run", "--dir", ".", component]))
        if options.node:
            browser = work / "client.wasm"
            invoke([*native, *flags, "--target", "wasm32-browser", "-o", browser])
            offline.append(app([str(Path(options.node).resolve()), "standalone/tests/browser-command.mjs", str(browser.resolve())]))

    expected = [
        ("sim.tcp_connect", [7], True),
        ("sim.tcp_connect", [7], False),
        ("sim.tcp_write", [7, {"length": len(request_bytes), "sha256": hashlib.sha256(request_bytes).hexdigest()}], some(len(request_bytes))),
        ("sim.tcp_read", [7, 0], "None"),
        ("sim.tcp_read", [7, 1], some({"bytes": "ff"})),
        ("sim.tcp_read", [7, 10], some("")),
        ("sim.tcp_read", [7, 1], some("")),
        ("sim.tcp_close", [7], True),
        ("sim.tcp_read", [7, 1], "None"),
    ]

    def exchange(call, function, respond):
        with socket.socket() as listener, ThreadPoolExecutor(1) as executor:
            listener.bind(("127.0.0.1", 0))
            listener.listen(1)
            listener.settimeout(20)
            host, port = listener.getsockname()
            manifest.write_text(json.dumps({"timeout_ms": 500, "endpoints": [
                {"id": 7, "address": f"{host}:{port}"}
            ]}), encoding="utf-8")
            pending = executor.submit(read_request, listener, respond)
            result = json.loads(call(function, 7, "--tcp", manifest))
            pending.result(timeout=5)
        manifest.unlink()
        return result

    record = None
    for host in live:
        result = exchange(host, "exchange", True)
        assert result["tcp"] is True and result["result"] == some({"bytes": "ff"}), result
        assert [(entry["call"], entry["arguments"], entry["value"]) for entry in result["trace"]] == expected, result
        if record is not None:
            assert result == record, (result, record)
        record = result
        timed_out = exchange(host, "timeout", False)
        assert timed_out["result"] == "None" and timed_out["trace"][-1]["value"] is True, timed_out

    replay.write_text(json.dumps(record), encoding="utf-8")
    for host in offline:
        assert json.loads(host("exchange", 7, "--replay", replay)) == record
        disabled = json.loads(host("exchange", 7))
        assert "tcp" not in disabled and disabled["result"] == "None", disabled
        host("exchange", 8, "--replay", replay, error="E_REPLAY_TCP")
    for index, replacement in [(2, some(len(request_bytes) + 1)), (4, some("two")), (6, some("x")), (8, some(""))]:
        altered = json.loads(json.dumps(record))
        altered["trace"][index]["value"] = replacement
        replay.write_text(json.dumps(altered), encoding="utf-8")
        for host in offline:
            host("exchange", 7, "--replay", replay, error="E_REPLAY_TCP")
    manifest.write_text('{"endpoints":[{"id":7,"address":"localhost:80"}]}', encoding="utf-8")
    for host in live:
        host("exchange", 7, "--tcp", manifest, error="E_TCP")
        host("exchange", 7, "--tcp", manifest, "--replay", replay, error="E_TCP")

print("TCP client, deadlines, proof bounds, and offline replay verified")
