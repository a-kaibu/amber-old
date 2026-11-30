import json
import os
import socket
import subprocess
import sys
from pathlib import Path


amber, wasmtime, component = (str(Path(path).resolve()) for path in sys.argv[1:])
windows = sys.platform == "win32"
native_target = "x86_64-windows" if windows else "x86_64-linux"
native_suffix = ".exe" if windows else ".elf"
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


def invoke(command, **options):
    args = [arg.as_posix() if isinstance(arg, Path) else arg for arg in command]
    if windows and isinstance(command[0], Path):
        args[0] = str(command[0].resolve())
    return subprocess.run(args, **options)


def run(host, function, *options, file=source):
    return invoke(
        [*host, "run", file, function, *options],
        env=env,
        check=True,
        capture_output=True,
        timeout=30,
    ).stdout


def round_trip(call, payload=value):
    # A nonblocking poll can precede delivery even over loopback.
    for _ in range(8):
        trace = call()
        record = json.loads(trace)
        received = record["result"]
        assert record["network"] == "udp", record
        assert record["trace"] == [
            {"call": "sim.send", "arguments": [1, 2, payload], "value": True},
            {"call": "sim.receive", "arguments": [2], "value": received},
        ], record
        if received != "None":
            assert received == {"tag": "Some", "values": [payload]}, record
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
    rejected = invoke(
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
    (None, build / f"udp-app{native_suffix}", [], []),
    ("wasm32-wasip3", build / "udp-app.wasm", [wasmtime, "run", "--dir", "."], [
        wasmtime, "run", "--dir", ".", "-S", "inherit-network=y"
    ]),
):
    options = ["--target", target, "--runtime-template", component] if target else []
    invoke([amber, "build", source, "-o", output, *options], env=env, check=True, timeout=30)
    with socket.socket(type=socket.SOCK_DGRAM) as first, socket.socket(type=socket.SOCK_DGRAM) as second:
        write_config(config, reserve(first), reserve(second), True)
    request = {"function": "round_trip", "args": [value], "seed": 23, "trace": True}
    application_trace = round_trip(
        lambda: invoke(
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
    replayed = invoke(
        replay_app,
        input=json.dumps(request).encode(),
        env=env,
        check=True,
        capture_output=True,
        timeout=30,
    )
    assert replayed.stdout == other_trace
    request["args"] = [value + 1]
    rejected = invoke(
        replay_app,
        input=json.dumps(request).encode(),
        env=env,
        capture_output=True,
        timeout=30,
    )
    assert rejected.returncode != 0 and b"E_REPLAY_NETWORK" in rejected.stderr

plan = build / "udp.ir"
invoke(
    [amber, "emit-core", source, plan], env=env, check=True, capture_output=True, timeout=30
)
replayed_plan = invoke(
    [*wasi, "run-ir", plan, "--replay", recorded],
    input=json.dumps({"function": "round_trip", "args": [value], "trace": True}).encode(),
    env=env,
    check=True,
    capture_output=True,
    timeout=30,
)
assert replayed_plan.stdout == recorded.read_bytes()

def run_command(command, request, *options, error=None):
    completed = invoke(
        [*command, *options], input=json.dumps(request).encode(), env=env,
        capture_output=True, timeout=40,
    )
    if error:
        assert completed.returncode and error.encode() in completed.stderr and not completed.stdout, completed
    else:
        assert completed.returncode == 0, completed
    return completed.stdout


aot_source = build / "udp-aot.amber"
aot_source.write_text("""module packets layer app;
type Word = Int where self >= -9223372036854775808 && self <= 9223372036854775807;
private fn receive_word() -> Option<Int> effects {Network} {
    return sim.receive(2);
}
fn round_trip(value: Word) -> Option<Int> effects {Network} {
    let sent = sim.send(1, 2, value);
    return receive_word();
}
fn local_round_trip(value: Word) -> Option<Int> effects {Process} {
    let saved = sim.put_local(2, 5, value);
    return sim.get_local(2, 5);
}
""")
aot = build / "udp-aot.wasm"
alternate = build / "udp-aot-wasi.wasm"
flags = ["build", aot_source, "--aot", "--entry", "round_trip", "--target", "wasm32-wasip3"]
for host, product in ((native, aot), (wasi, alternate)):
    invoke([*host, *flags, "-o", product], env=env, check=True, timeout=40)
assert aot.read_bytes() == alternate.read_bytes()
assert b"wasi:sockets" in aot.read_bytes() and b"amber-ir-v1" not in aot.read_bytes()
live = [wasmtime, "run", "--dir", ".", "-S", "inherit-network=y", aot]
offline = [wasmtime, "run", "--dir", ".", aot]
native_aot = build / f"udp-aot{native_suffix}"
native_alternate = build / f"udp-aot-from-wasi{native_suffix}"
flags = ["build", aot_source, "--aot", "--entry", "round_trip", "--target", native_target]
for host, product in ((native, native_aot), (wasi, native_alternate)):
    invoke([*host, *flags, "-o", product], env=env, check=True, timeout=40)
assert native_aot.read_bytes() == native_alternate.read_bytes()
assert native_aot.read_bytes().startswith(b"MZ" if windows else b"\x7fELF")
assert b"amber-ir-v1" not in native_aot.read_bytes()
if not windows:
    native_alternate.chmod(0o755)
payload = -(1 << 63)
request = {"function": "round_trip", "args": [payload], "seed": 23, "trace": True}
aot_config = build / "udp-aot.json"
aot_recording = build / "udp-aot-record.json"
with socket.socket(type=socket.SOCK_DGRAM) as first, socket.socket(type=socket.SOCK_DGRAM) as second:
    write_config(aot_config, reserve(first), reserve(second), True)
record = round_trip(lambda: run_command(live, request, "--network", aot_config), payload)
run_command(live, {**request, "faults": {"delay": [[1, 2]]}}, "--network", aot_config,
            error="E_NETWORK")
aot_config.unlink()
aot_recording.write_bytes(record)
assert run_command(offline, request, "--replay", aot_recording) == record
assert run_command([native_alternate], request, "--replay", aot_recording) == record
assert run([amber], "round_trip", "--args", json.dumps([payload]), "--replay", aot_recording) == record
with socket.socket(type=socket.SOCK_DGRAM) as first, socket.socket(type=socket.SOCK_DGRAM) as second:
    write_config(aot_config, reserve(first), reserve(second), True)
native_record = round_trip(lambda: run_command([native_aot], request, "--network", aot_config), payload)
aot_config.unlink()
assert native_record == record
aot_recording.write_bytes(native_record)
assert run_command(offline, request, "--replay", aot_recording) == native_record
altered = json.loads(record)
altered["trace"][1]["arguments"] = [1]
aot_recording.write_text(json.dumps(altered))
run_command(offline, request, "--replay", aot_recording, error="E_REPLAY_NETWORK")
altered = json.loads(record)
wide_payload = {"tag": "Some", "values": [1 << 63]}
altered["trace"][1]["value"] = altered["result"] = wide_payload
aot_recording.write_text(json.dumps(altered))
run_command(offline, request, "--replay", aot_recording, error="E_EFFECT_RANGE")
run_command([native_aot], request, "--replay", aot_recording, error="E_EFFECT_RANGE")

local = build / "process-aot.wasm"
alternate = build / "process-aot-from-wasi.wasm"
flags = ["build", aot_source, "--aot", "--entry", "local_round_trip", "--target", "wasm32-wasip3"]
for host, product in ((native, local), (wasi, alternate)):
    invoke([*host, *flags, "-o", product], env=env, check=True, timeout=40)
assert local.read_bytes() == alternate.read_bytes()
assert b"wasi:sockets" not in local.read_bytes()
local_command = [wasmtime, "run", "--dir", ".", local]
request = {"function": "local_round_trip", "args": [payload], "trace": True}
assert json.loads(run_command(local_command, request))["result"] == {
    "tag": "Some", "values": [payload],
}

# The recorded network mode carries through even when no socket operation ran.
with socket.socket(type=socket.SOCK_DGRAM) as first, socket.socket(type=socket.SOCK_DGRAM) as second:
    write_config(aot_config, reserve(first), reserve(second), True)
local_trace = run(native, "local_round_trip", "--args", json.dumps([payload]),
                  "--network", aot_config, file=aot_source)
assert json.loads(local_trace)["network"] == "udp"
run_command(local_command, request, "--network", aot_config, error="E_NETWORK")
aot_config.unlink()
aot_recording.write_bytes(local_trace)
assert run_command(local_command, request, "--replay", aot_recording) == local_trace
altered = json.loads(local_trace)
altered["trace"].pop()
aot_recording.write_text(json.dumps(altered), encoding="utf-8")
run_command(local_command, request, "--replay", aot_recording, error="E_REPLAY_MISMATCH")

request["faults"] = {"crash": [[2, 2, 3]]}
assert json.loads(run_command(local_command, request))["result"] == "None"

replication = build / "replication-aot.wasm"
replication_native = build / f"replication-aot{native_suffix}"
example = Path("examples/billing")
entry = "replication.replication_recovers"
for target, product in (("wasm32-wasip3", replication), (native_target, replication_native)):
    invoke(
        [amber, "build", example, "--aot", "--entry", entry, "--target", target, "-o", product],
        env=env, check=True, timeout=40,
    )
oracle = build / f"replication-oracle{native_suffix}"
invoke([amber, "build", example, "--target", native_target, "-o", oracle],
               env=env, check=True, timeout=40)
process = [wasmtime, "run", "--dir", ".", replication]
faults = {"delay": [[1, 2]], "partition": [[2, 1, 3, 5]], "crash": [[2, 7, 9]]}
for seed in range(32):
    request = {"function": entry, "args": [], "seed": seed, "trace": True, "faults": faults}
    output = run_command(process, request)
    assert output == run_command([oracle], request) == run_command([replication_native], request)
    assert json.loads(output)["result"] is True
    aot_recording.write_bytes(output)
    del request["faults"]
    assert run_command(process, request, "--replay", aot_recording) == output
    assert run_command([replication_native], request, "--replay", aot_recording) == output

print(f"{native_target} and Preview 3 AOT matched live UDP, offline replay and simulated replica failures")
