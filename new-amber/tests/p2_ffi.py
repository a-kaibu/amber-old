import argparse
import json
import os
import platform
from pathlib import Path
import struct
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from p0 import ROOT, cli, execute, sidecar
from p1_stream import CORPUS, compare, digest, frozen, operations, partition_pairs


ABI = ROOT / "ffi"
LOCK = ROOT / "examples/p2-stream-contract-set.json"
SOURCE = ROOT / "examples/up-stream-sse2.amber"


def wire(rows, trace):
    request = bytearray()
    expected = bytearray(struct.pack("<I", trace["workspace_alignment"] << 16 | trace["workspace_size"]))
    for row, answer in zip(rows, trace["observations"], strict=True):
        op = row["op"]
        if op == "init":
            request.extend(struct.pack("<BIQ", 0, row["width"], row["max_rows"]))
        elif op == "step":
            request.extend(struct.pack("<BBII", 1, row["final_input"], len(row["input"]), len(row["output"])))
            request.extend(bytes(row["input"]))
            request.extend(bytes(row["output"]))
        else:
            assert op == "reset"
            request.append(2)
        status = ["ok", "need_input", "need_output", "done", "error"].index(answer["status"])
        error = [None, "invalid_state", "invalid_argument", "truncated_row", "limit_reached"].index(answer["error"])
        expected.extend(struct.pack("<I", status | error << 4 | answer["consumed"] << 8 | answer["written"] << 16))
        if op == "step":
            expected.extend(bytes(answer["output"]))
    return request, expected


def run_client(argv, request, expected, artifact, proof, rows, input_path, runner, lock):
    started = time.perf_counter()
    process = subprocess.run([str(arg) for arg in argv], input=request,
                             capture_output=True, timeout=20, env={**os.environ, "PATH": ""})
    elapsed = (time.perf_counter() - started) * 1000
    assert process.returncode == 0, (argv, process.stderr)
    assert process.stdout == expected, (
        argv, next((i for i, (a, b) in enumerate(zip(process.stdout, expected)) if a != b), None),
        len(process.stdout), len(expected))
    raw = sidecar(artifact, f".{runner}.trace")
    raw.write_bytes(process.stdout)
    frozen(sidecar(artifact, f".{runner}.json"), {
        "schema": "amber-ffi-receipt-v1",
        "artifact": digest(artifact),
        "proof": digest(proof),
        "expected_contract_set": digest(lock),
        "operations": digest(input_path),
        "trace": digest(raw),
        "runner": runner,
        "environment": platform.platform(),
        "cases": len(rows),
        "test": "passed",
        "runner_ms": elapsed,
    })
    print(f"{runner}: {len(rows)} operations match the public Up trace")


def main():
    parser = argparse.ArgumentParser()
    for flag in ("tool", "prover", "out"):
        parser.add_argument(f"--{flag}", type=Path, required=True)
    parser.add_argument("--cxx", type=Path)
    parser.add_argument("--go", type=Path)
    parser.add_argument("--release", action="store_true")
    parser.add_argument("--workspace", action="store_true")
    args = parser.parse_args()
    tool, prover, work = (p.resolve() for p in (args.tool, args.prover, args.out))
    lock = ROOT / "examples/workspace/p2.contract-set.json" if args.workspace else LOCK
    source = ROOT / "examples/workspace/p2.json" if args.workspace else SOURCE
    work.mkdir(parents=True, exist_ok=True)
    rows = list(operations(json.loads(CORPUS.read_bytes())))
    partition_pairs(rows)
    input_path = work / "oracle-operations.json"
    frozen(input_path, rows)
    assert digest(input_path) == json.loads(lock.read_bytes())["stream"]["operations"]
    trace = cli(tool, "oracle-up", input_path)["detail"]
    request, expected = wire(rows, trace)
    (work / "expected.trace").write_bytes(expected)
    assert digest(work / "expected.trace") == json.loads(lock.read_bytes())["stream"]["ffi_trace"]
    (work / "ffi-operations.bin").write_bytes(request)
    shared, archive = work / "libamber_up.so", work / "libamber_up.a"

    for kind, file in [("shared", shared), ("static", archive)]:
        cli(tool, "build-lib", source, kind, file)
        layout = sidecar(file, ".layout.json")
        proof = sidecar(file, ".proof.json")
        assert cli(tool, "verify", file, layout, lock, prover, proof)["proof"] == "verified"
        assert cli(tool, "audit", file, layout, lock, proof)["proof"] == "verified"
        model = cli(tool, "model-up", file, layout, lock, input_path)["detail"]
        for row in model["observations"]:
            row["workspace"] = row.pop("state") or [0xa5] * model["workspace_size"]
        compare(trace, model, rows)

    # Even with an updated digest, a different PT_DYNAMIC tag cannot pass inspection.
    edited = work / "N05-modified-dynamic.so"
    content = bytearray(shared.read_bytes())
    assert content[4096:4104] == (4).to_bytes(8, "little")
    content[4096:4104] = (22).to_bytes(8, "little")
    edited.write_bytes(content)
    failure = cli(tool, "verify", edited, sidecar(shared, ".layout.json"), lock, prover,
                  work / "N05-modified-dynamic.proof.json", code=1)
    assert failure["diagnostic"]["obligation"] == "artifact-profile"

    if not sys.platform.startswith("linux") or platform.machine() not in ("x86_64", "AMD64"):
        print("Linux C++, Go, Python FFI and archive execution not_run")
        return
    if args.cxx is None or args.go is None:
        parser.error("Linux FFI tests require --cxx and --go")
    cxx, go = args.cxx.resolve(), args.go.resolve()
    cpp_client, go_client, static_client = (work / n for n in ("cpp-client", "go-client", "static-client"))
    subprocess.run([cxx, "-std=c++17", "-O2", ABI / "cpp_client.cpp", "-ldl", "-o", cpp_client], check=True, timeout=90)
    subprocess.run([cxx, "-std=c++17", "-O2", "-static", "-no-pie", "-DAMBER_STATIC_LINK",
                    ABI / "cpp_client.cpp", archive, "-o", static_client], check=True, timeout=90)
    subprocess.run([go, "build", "-trimpath", "-o", go_client, ABI / "go_client" / "main.go"],
                   env={**os.environ, "CGO_ENABLED": "1", "GO111MODULE": "off", "GOTOOLCHAIN": "local"},
                   check=True, timeout=90)
    host_layout = sidecar(static_client, ".layout.json")
    host_proof = sidecar(static_client, ".proof.json")
    cli(tool, "attach-static", static_client, archive, sidecar(archive, ".layout.json"), lock, host_layout)
    assert cli(tool, "verify", static_client, host_layout, lock, prover, host_proof)["proof"] == "verified"
    checked = cli(tool, "audit", static_client, host_layout, lock, host_proof)
    bound = checked["detail"]["binding"]
    assert checked["proof"] == "verified" and bound["format"] == "linked_static"
    assert bound["guarantees"]["scope"] == "component"
    assert not bound["guarantees"]["external"]
    validate_linked_mutations(tool, prover, static_client, host_layout, work, lock)

    guarded_input = work / "ffi-native-operations.json"
    frozen(guarded_input, {"operations": rows})
    guarded = execute([sys.executable, ROOT / "tests/linux-runner.py", shared,
                       sidecar(shared, ".layout.json"), guarded_input])
    compare(trace, json.loads(guarded), rows)
    guarded_file = sidecar(shared, ".native.trace.json")
    frozen(guarded_file, json.loads(guarded))
    frozen(sidecar(shared, ".native.json"), {
        "schema": "amber-native-component-receipt-v1",
        "artifact": digest(shared),
        "proof": digest(sidecar(shared, ".proof.json")),
        "trace": digest(guarded_file),
        "operations": digest(input_path),
        "runner": "linux-x86-64",
        "environment": platform.platform(),
        "cases": len(rows),
        "test": "passed",
    })
    print(f"linux-x86-64 shared component with guard pages: {len(rows)} operations agree")

    for command, artifact, runner in [
        ([cpp_client, shared], shared, "cpp"),
        ([go_client, shared], shared, "go"),
        ([sys.executable, ABI / "python_client.py", shared], shared, "python"),
        ([static_client], static_client, "static-link"),
    ]:
        run_client(command, request, expected, artifact, sidecar(artifact, ".proof.json"), rows, input_path, runner, lock)

    if args.release:
        result = cli(tool, "gate", work, lock, CORPUS)
        assert result["proof"] == "verified" and result["test"] == "passed"
        print("P2 component gate: passed")
        proof = sidecar(shared, ".go.json")
        prior = proof.read_bytes()
        try:
            altered = json.loads(prior)
            altered["artifact"] = "0" * 64
            frozen(proof, altered)
            rejects = cli(tool, "gate", work, lock, CORPUS, code=1)
            assert "go FFI receipt" in rejects["diagnostic"]["message"], rejects
        finally:
            proof.write_bytes(prior)
        if args.workspace:
            receipt = work / "workspace-tests.engine.json"
            prior = receipt.read_bytes()
            try:
                altered = json.loads(prior)
                altered["plan"] = "0" * 64
                frozen(receipt, altered)
                rejects = cli(tool, "gate", work, lock, CORPUS, code=1)
                assert "workspace engine receipts" in rejects["diagnostic"]["message"], rejects
            finally:
                receipt.write_bytes(prior)



def validate_linked_mutations(tool, prover, host, layout, work, lock):
    entries = json.loads(layout.read_bytes())["entries"]
    original = host.read_bytes()
    code = bytearray(original)
    start, end = entries["up_span"]
    add = bytes.fromhex("660ffcc1")
    assert original[start:end].count(add) == 1
    at = original.index(add, start, end)
    code[at:at + 4] = bytes.fromhex("660ff8c1")
    mutant = work / "N01-linked-subtract"
    mutant.write_bytes(code)
    failure = cli(tool, "verify", mutant, layout, lock, prover, sidecar(mutant, ".proof.json"), code=1)
    assert failure["proof"] == "refuted" and failure["diagnostic"]["obligation"] == "up_span.length-16.byte-0"
    assert cli(tool, "replay", mutant, layout, lock, failure["detail"]["replay"])["detail"]["model_replayed"]

    mappings = bytearray(original)
    phoff = struct.unpack_from("<Q", mappings, 32)[0]
    ph_size, ph_count = struct.unpack_from("<HH", mappings, 54)
    for i in range(ph_count):
        pos = phoff + i * ph_size
        kind, flags, offset, _, _, file_size = struct.unpack_from("<IIQQQQ", mappings, pos)
        if kind == 1 and offset <= start < offset + file_size:
            struct.pack_into("<I", mappings, pos + 4, flags | 2)
            break
    else:
        raise AssertionError("linked text segment not found")
    mutant = work / "N05-writable-link"
    mutant.write_bytes(mappings)
    failure = cli(tool, "verify", mutant, layout, lock, prover, sidecar(mutant, ".proof.json"), code=1)
    assert "exclusive RX" in failure["diagnostic"]["message"], failure


if __name__ == "__main__":
    main()
