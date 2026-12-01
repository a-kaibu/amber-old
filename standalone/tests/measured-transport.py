import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, wasmtime, component = (str(Path(arg).resolve()) for arg in sys.argv[1:4])
environment = {**os.environ, "PATH": ""}
hosts = ([amber], [wasmtime, "run", "--dir", ".", component])
program = """module measured_transport layer domain;

linear enum Cursor { Live(Int) }
linear enum Progress { Done(Cursor) }

private fn unit() -> Int effects {}
  decreases 9000;
  ensures result == 1;
{
  return 1;
}

private fn pull(cursor: Cursor, steps: Int) -> Progress effects {Tcp}
  decreases 2 * steps + 2;
  requires steps >= 0;
  ensures match (result) {
    Done(next) => match (next) { Live(value) => match (cursor) { Live(original) => value == original, }, },
  };
{
  let data = tcp.read(7, unit());
  return drain(cursor, steps);
}

private fn drain(cursor: Cursor, steps: Int) -> Progress effects {Tcp}
  decreases 2 * steps + 1;
  requires steps >= 0;
  ensures match (result) {
    Done(next) => match (next) { Live(value) => match (cursor) { Live(original) => value == original, }, },
  };
{
  return if (steps == 0) { Progress.Done(cursor) } else { pull(cursor, steps - 1) };
}

fn run(steps: Int) -> Int effects {Tcp}
  requires steps >= 0;
  ensures result == 17;
{
  return match (drain(Cursor.Live(17), steps)) { Done(next) => match (next) { Live(value) => value, }, };
}
"""
independent = """module independent layer domain;

private fn connect() -> Bool effects {Tcp}
  decreases 0;
{
  return tcp.connect(7);
}

fn impossible() -> Bool effects {Tcp}
  ensures result;
{
  let first = connect();
  return first == connect();
}
"""
transfer = """module transport layer app;

fn transfer() -> Bool effects {Tcp} {
  let connected = tcp.connect(7);
  let written = connected && tcp_io.write_all(7, "abcdef");
  let received = if (written) { tcp_io.read_exact(7, 6) } else { Option::<String>.None };
  let closed = tcp.close(7);
  return closed && received == Option::<String>.Some("uvwxyz");
}
"""


def invoke(host, *args, error=None):
    result = subprocess.run([*host, *(str(arg) for arg in args)], capture_output=True,
                            env=environment, timeout=180)
    if error:
        assert result.returncode != 0 and error in result.stderr, result.stderr
        return None
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


with tempfile.TemporaryDirectory(prefix="measured-transport-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    source = work / "transport.amber"
    source.write_text(program, encoding="utf-8")
    proof = work / "transport.proof"
    count = invoke(hosts[0], "certify", source, proof)["proved"]
    assert count > 0 and invoke(hosts[1], "audit", source, proof)["certified"] == count
    broken = work / "broken.amber"
    for host in hosts:
        record = invoke(host, "run", source, "run", "--args", "[14]")
        assert record["result"] == 17 and len(record["trace"]) == 14
        assert all(event == {"call": "sim.tcp_read", "arguments": [7, 1], "value": "None"}
                   for event in record["trace"])
        for text, error in (
            (program.replace("pull(cursor, steps - 1)", "pull(cursor, steps)"), b"E_MEASURE"),
            (program.replace("return drain(cursor, steps);",
                             "let again = drain(cursor, steps);\n"
                             "  let used = match (again) { Done(next) => match (next) { Live(value) => value, }, };\n"
                             "  return drain(cursor, steps);"),
             b"E_LINEAR_USED"),
            (program.replace("effects {Tcp}", "effects {Tcp, Storage}"), b"E_MEASURE"),
            (independent, b"contract or call obligation failed for impossible"),
        ):
            broken.write_text(text, encoding="utf-8")
            invoke(host, "certify", broken, work / "broken.proof", error=error)


    def event(call, arguments, value):
        return {"call": "sim.tcp_" + call, "arguments": arguments, "value": value}

    def written(data, size):
        wire = {"length": len(data), "sha256": hashlib.sha256(data.encode()).hexdigest()}
        return event("write", [7, wire], {"tag": "Some", "values": [size]})

    def received(limit, data):
        return event("read", [7, limit], {"tag": "Some", "values": [data]})

    trace = [event("connect", [7], True), written("abcdef", 2), written("cd", 2), written("ef", 2),
             received(6, "uv"), received(2, "w"), received(1, "x"), received(2, "yz"),
             event("close", [7], True)]
    recording = {"result": True, "seed": 1, "trace": trace, "tcp": True}
    replay = work / "short-io.json"
    replay.write_text(json.dumps(recording), encoding="utf-8")
    project = work / "project"
    project.mkdir()
    (project / "transport.amber").write_text(transfer, encoding="utf-8")
    (project / "policy.json").write_text(json.dumps({
        "stdlib": ["tcp_io"], "layers": {"app": {"depends_on": ["stdlib_io"], "effects": ["Tcp"]}},
    }), encoding="utf-8")
    for host in hosts:
        assert invoke(host, "run", project, "transport.transfer", "--replay", replay) == recording

print(f"Measured TCP calls preserve linear ownership and verify independent effects ({count} obligations)")
