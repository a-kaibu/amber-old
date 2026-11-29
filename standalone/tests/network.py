import json
import os
import socket
import subprocess
import sys
from pathlib import Path


amber, wasmtime, component = sys.argv[1:]
build = Path("build")
source = build / "udp.amber"
source.write_text(
    """module packets layer app;
fn round_trip(value: Int) -> Option<Int> effects {Network} {
    let sent = sim.send(1, 2, value);
    return sim.receive(2);
}
fn send(value: Int) -> Bool effects {Network} {
    return sim.send(1, 2, value);
}
fn poll() -> Option<Int> effects {Network} {
    return sim.receive(1);
}
""",
    encoding="utf-8",
)
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
wasi_live = [wasmtime, "run", "--dir", ".", "-S", "inherit-network=y", component]
value = -(1 << 519) + 23
args = ["--args", json.dumps([value])]
env = dict(os.environ, PATH="")
expected = {"tag": "Some", "values": [value]}


def run(host, function, *options):
    return subprocess.run(
        [*host, "run", source, function, *options],
        env=env,
        check=True,
        capture_output=True,
        timeout=30,
    ).stdout


def round_trip(call):
    # A nonblocking poll can precede delivery even over loopback.
    for _ in range(8):
        trace = call()
        record = json.loads(trace)
        received = record["result"]
        assert record["network"] == "udp", record
        assert record["trace"] == [
            {"call": "sim.send", "arguments": [1, 2, value], "value": True},
            {"call": "sim.receive", "arguments": [2], "value": received},
        ], record
        if received != "None":
            assert received == expected, record
            return trace
    raise AssertionError(f"Loopback message did not arrive: {trace!r}")


def address(sock):
    host, port = sock.getsockname()
    return f"{host}:{port}"


def write_config(path, first, second, bind_second):
    path.write_text(
        json.dumps(
            {
                "nodes": [
                    {"id": 1, "address": first, "bind": True},
                    {"id": 2, "address": second, "bind": bind_second},
                ]
            }
        ),
        encoding="utf-8",
    )


def reserve(sock):
    sock.bind(("127.0.0.1", 0))
    return address(sock)


config = build / "udp.json"
recorded = build / "udp-record.json"
for live, offline in ((native, wasi), (wasi_live, native)):
    with socket.socket(type=socket.SOCK_DGRAM) as first, socket.socket(type=socket.SOCK_DGRAM) as second:
        write_config(config, reserve(first), reserve(second), True)
    trace = round_trip(lambda: run(live, "round_trip", *args, "--seed", "23", "--network", config))
    record = json.loads(trace)
    config.unlink()
    recorded.write_bytes(trace)
    assert run(offline, "round_trip", *args, "--replay", recorded) == trace
    record["trace"][1]["arguments"] = [1]
    recorded.write_text(json.dumps(record), encoding="utf-8")
    rejected = subprocess.run(
        [*offline, "run", source, "round_trip", *args, "--replay", recorded],
        env=env,
        capture_output=True,
        timeout=30,
    )
    assert rejected.returncode != 0 and b"E_REPLAY_NETWORK" in rejected.stderr

    with socket.socket(type=socket.SOCK_DGRAM) as peer:
        with socket.socket(type=socket.SOCK_DGRAM) as first:
            local = reserve(first)
            write_config(config, local, reserve(peer), False)
        peer.settimeout(5)
        sent = json.loads(run(live, "send", *args, "--network", config))
        assert sent["network"] == "udp" and sent["result"] is True
        payload, origin = peer.recvfrom(65508)
        assert ":".join(map(str, origin)) == local
        assert payload == b"amber-int-v1\0" + value.to_bytes(65, "big", signed=True)
        empty = json.loads(run(live, "poll", "--network", config))
        assert empty["result"] == "None"

assert "network" not in json.loads(run(native, "round_trip", *args))

applications = []
for target, output, host, host_live in (
    (None, build / "udp-app", [], []),
    ("wasm32-wasip3", build / "udp-app.wasm", [wasmtime, "run", "--dir", "."], [
        wasmtime, "run", "--dir", ".", "-S", "inherit-network=y"
    ]),
):
    options = ["--target", target, "--runtime-template", component] if target else []
    subprocess.run([amber, "build", source, "-o", output, *options], env=env, check=True, timeout=30)
    with socket.socket(type=socket.SOCK_DGRAM) as first, socket.socket(type=socket.SOCK_DGRAM) as second:
        write_config(config, reserve(first), reserve(second), True)
    request = {"function": "round_trip", "args": [value], "seed": 23, "trace": True}
    application_trace = round_trip(
        lambda: subprocess.run(
            [*host_live, output, "--network", config],
            input=json.dumps(request).encode(),
            env=env,
            check=True,
            capture_output=True,
            timeout=30,
        ).stdout
    )
    assert application_trace == trace, (application_trace, trace)
    config.unlink()
    applications.append(([*host, output], application_trace))

for (command, _), (_, other_trace) in zip(applications, reversed(applications)):
    request = {"function": "round_trip", "args": [value], "trace": True}
    recorded.write_bytes(other_trace)
    replay_app = [*command, "--replay", recorded]
    replayed = subprocess.run(
        replay_app,
        input=json.dumps(request).encode(),
        env=env,
        check=True,
        capture_output=True,
        timeout=30,
    )
    assert replayed.stdout == other_trace
    request["args"] = [value + 1]
    rejected = subprocess.run(
        replay_app,
        input=json.dumps(request).encode(),
        env=env,
        capture_output=True,
        timeout=30,
    )
    assert rejected.returncode != 0 and b"E_REPLAY_NETWORK" in rejected.stderr

plan = build / "udp.ir"
subprocess.run(
    [amber, "emit-core", source, plan], env=env, check=True, capture_output=True, timeout=30
)
replayed_plan = subprocess.run(
    [*wasi, "run-ir", plan, "--replay", recorded],
    input=json.dumps({"function": "round_trip", "args": [value], "trace": True}).encode(),
    env=env,
    check=True,
    capture_output=True,
    timeout=30,
)
assert replayed_plan.stdout == recorded.read_bytes()
