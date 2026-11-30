import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile


amber, template, target, *emulator = sys.argv[1:]


def run(command, *arguments, data=None, error=None):
    process = subprocess.run(
        [*map(str, command), *map(str, arguments)], input=data,
        capture_output=True, timeout=900 if emulator else 240, env={**os.environ, "PATH": ""},
    )
    if error:
        assert process.returncode and error.encode() in process.stderr and not process.stdout, process
    else:
        assert process.returncode == 0, process
    return process.stdout


with tempfile.TemporaryDirectory(prefix="compiler-native-", dir="build") as directory:
    work = Path(directory)
    if work.is_absolute():
        work = work.relative_to(Path.cwd())
    suffix = ".exe" if target.endswith("-windows") else ""
    compiler, source, next_compiler = work / f"amber{suffix}", work / "compiler.amber", work / f"next{suffix}"
    run([amber], "assemble", "compiler", source)
    run([amber], "link-compiler", source, template, compiler, "--aot")
    binary = compiler.read_bytes()
    if suffix:
        pe = int.from_bytes(binary[0x3c:0x40], "little")
        machine = {"x86_64-windows": b"\x64\x86", "aarch64-windows": b"\x64\xaa"}[target]
        assert binary[:2] == b"MZ" and binary[pe:pe+6] == b"PE\0\0" + machine
    elif target == "aarch64-macos":
        assert binary[:8] == b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01"
        run(["/usr/bin/codesign"], "--verify", "--strict", compiler)
        bootstrap = work / "bootstrap"
        run([amber], "self-compile", source, bootstrap, "--aot", "--target", target)
        run(["/usr/bin/codesign"], "--verify", "--strict", bootstrap)
        assert run([bootstrap], data=source.read_bytes()).rstrip(b"\r\n") == Path(
            "standalone/seed/compiler.ir"
        ).read_bytes().rstrip(b"\r\n")
    else:
        assert binary[:4] == b"\x7fELF" and binary[18:20] == b"\xb7\0"
    assert Path("standalone/seed/compiler.ir").read_bytes() not in binary
    linked = [*emulator, compiler]

    billing = Path("examples/billing")
    expected = run([amber], "check", billing, "--json")
    assert json.loads(expected)["ok"]
    assert run(linked, "check", billing, "--json") == expected
    run(linked, "link-compiler", source, compiler, next_compiler, "--aot")
    assert binary == next_compiler.read_bytes()

    proof = work / "billing.proof.json"
    run(linked, "certify", billing, proof)
    assert json.loads(run([amber], "audit", billing, proof))["certified"] > 0
    assert run([amber], "audit", billing, proof) == run(linked, "audit", billing, proof)

    def build(source, entry=None):
        application = work / f"app{suffix}"
        select = [] if entry is None else ["--entry", entry]
        flags = ["--aot", "--target", target, *select]
        run(linked, "build", source, *flags, "-o", application)
        cross = work / f"cross{suffix}"
        run([amber], "build", source, *flags, "-o", cross)
        assert application.read_bytes() == cross.read_bytes()
        if target == "aarch64-macos":
            run(["/usr/bin/codesign"], "--verify", "--strict", application)
        return [*emulator, application]

    byte_command = build("examples/bootstrap/receipt.amber")
    assert run(byte_command, data=b"balance=") == b"balance=75"

    function = "adapter.count_flags"
    command = build(billing, function)
    request = {"function": function, "args": [2**64 - 1], "trace": True}
    data = json.dumps(request).encode()
    trace = run([amber], "run", billing, function, "--args", "[18446744073709551615]")
    assert json.loads(trace)["result"] == 64
    assert run(command, data=data) == trace
    record = work / "trace.json"
    record.write_bytes(trace)
    assert run(command, "--replay", record, data=data) == trace
    request["args"] = [2**64]
    run(command, data=json.dumps(request).encode(), error="E_PRECONDITION")

    aggregate = work / "checkout.amber"
    aggregate.write_text("""module checkout layer app;
type Amount = Int where self >= 0 && self <= 1000;
enum Payment { Paid(Int, Bool, String), Declined(Int) }
fn main(balance: Amount, amount: Amount, label: String) -> Payment effects {Random} {
    let sample = sim.roll();
    return if balance >= amount { Payment.Paid(balance - amount, sample < 50, label + "!") }
           else { Payment.Declined(balance) };
}
""")
    command = build(aggregate)
    for args in ([100, 25, "\u6771\u4eac"], [3, 4, ""]):
        trace = run([amber], "run", aggregate, "main", "--args", json.dumps(args))
        data = json.dumps({"function": "main", "args": args, "trace": True}).encode()
        assert run(command, data=data) == trace

    function = "replication.replication_recovers"
    command = build(billing, function)
    faults = {"delay": [[1, 2]], "partition": [[1, 2, 3, 5]], "crash": [[2, 7, 9]]}
    request = {"function": function, "args": [], "seed": 31, "faults": faults, "trace": True}
    data = json.dumps(request).encode()
    trace = run([amber], "run", billing, function, "--seed", 31, "--faults", json.dumps(faults))
    assert json.loads(trace)["result"] is True
    assert run(command, data=data) == trace
    record.write_bytes(trace)
    assert run(command, "--replay", record, data=data) == trace

    payment = work / f"billing{suffix}"
    run(linked, "build", billing, "--target", target, "-o", payment)
    assert b"amber-application-v1" not in payment.read_bytes()
    if target == "aarch64-macos":
        run(["/usr/bin/codesign"], "--verify", "--strict", payment)
    payment = [*emulator, payment]
    assert run(payment, data=b'{"function":"ledger.debit","args":[100,25]}') == b"75\n"
    assert run(payment, "--replay", record, data=data) == trace

    aggregate.write_text("""module status layer app;
fn main() -> Bool effects {Storage} requires state(1) == 0;
{ return sim.save(1, 75); }
""")
    assert run(build(aggregate)) == b""

print(f"{target} compiler self-linked and matched proof checking, replay and application code generation")
