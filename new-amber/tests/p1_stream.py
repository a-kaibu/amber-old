import argparse
import hashlib
import json
from pathlib import Path
import platform
import random
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from p0 import LOCK, ROOT, cli, execute, sidecar, write

STREAM_LOCK = ROOT / "examples/p1-stream-contract-set.json"
CORPUS = ROOT / "examples/p1-stream-corpus.json"


def init(width, max_rows):
    return {"op": "init", "width": width, "max_rows": max_rows}


def step(data, capacity, final=False):
    return {"op": "step", "input": list(data), "output": [109] * capacity, "final_input": final}


def operations(corpus):
    max_u64 = (1 << 64) - 1
    yield init(0, 1)
    yield init(65, 0)
    yield init(64, (max_u64 // 64) + 1)
    yield init(1, max_u64)
    yield step([4, 3], 3)
    yield init(2, max_u64)
    yield step([], 0, True)
    yield step(range(65), 65, True)
    yield {"op": "reset"}
    yield step([4, 3], 65)
    yield step([], 0)
    yield {"op": "reset"}
    yield step(range(65), 64, True)
    yield init(1, 0)
    yield step([], 0, True)
    yield {"op": "reset"}
    yield step([1], 0, True)
    yield init(2, 1)
    yield step([4], 2, True)
    yield {"op": "reset"}
    yield step([255, 4, 9], 2, True)
    yield {"op": "reset"}
    yield step([255, 4], 2, True)
    yield init(64, max_u64 // 64)
    yield step(range(64), 64, True)

    random_bytes = random.Random(corpus["seed"])
    for width in range(corpus["min_width"], corpus["max_width"] + 1):
        data = random_bytes.randbytes(width * 3)
        yield init(width, 3)
        consumed = 0
        while consumed < len(data):
            remaining = data[consumed:]
            chunk = remaining[:random_bytes.randrange(1, 65)]
            capacity = random_bytes.randrange(1, 65)
            yield step(chunk, capacity, len(chunk) == len(remaining))
            consumed += min(len(chunk), capacity)
        yield {"op": "reset"}
        yield step([], 0)



def partition_pairs(rows):
    rng = random.Random(266146)
    pairs = []
    for width in (1, 15, 16, 17, 64):
        for truncate in (False, True):
            data = rng.randbytes(width * 3 - truncate)
            organized = []
            for take, capacity in ((64, 64), (11, 3)):
                rows.append(init(width, 3))
                first = len(rows)
                pos = 0
                while pos < len(data):
                    chunk = data[pos:pos + take]
                    rows.append(step(chunk, capacity, pos + len(chunk) == len(data)))
                    pos += min(len(chunk), capacity)
                organized.append((first, len(rows)))
            pairs.append(organized)
    return pairs


def compare_partitions(trace, pairs):
    def aggregate(begin, end):
        calls = trace["observations"][begin:end]
        restored = [byte for call in calls for byte in call["output"][:call["written"]]]
        last = calls[-1]
        return (restored, sum(call["consumed"] for call in calls),
                last["status"], last["error"], last["workspace"])

    for a, b in pairs:
        assert aggregate(*a) == aggregate(*b), (a, b)

def workspace_bytes(state, size):
    if state is None:
        return [0xa5] * size
    data = bytearray(size)
    data[0:8] = state["budget"].to_bytes(8, "little")
    data[8:16] = state["total"].to_bytes(8, "little")
    data[16:19] = [state["width"], state["col"], ["active", "done", "failed"].index(state["phase"])]
    data[24:88] = bytes(state["previous_row"])
    return list(data)



def frozen(path, value):
    path.write_bytes((json.dumps(value, sort_keys=True, separators=(",", ":")) + "\n").encode())


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def receipt(file, target, kind, runner, env, binding, input_path, trace, lock):
    trace_file = sidecar(file, f".{kind}.trace.json")
    frozen(trace_file, trace)
    frozen(sidecar(file, f".{kind}.json"), {
        "schema": "amber-machine-test-v1",
        "artifact": digest(file),
        "layout": digest(sidecar(file, ".layout.json")),
        "expected_contract_set": digest(lock),
        "target": target,
        "runner": runner,
        "environment": env,
        "corpus": digest(CORPUS),
        "test": "passed",
        "cases": len(trace["observations"]),
        "stream": {
            "model_release": binding["model_release"],
            "operations": digest(input_path),
            "trace": digest(trace_file),
            "entries": ["up_requirements", "up_init", "up_step", "up_reset"],
        },
    })


def main():
    parser = argparse.ArgumentParser()
    for name in ("tool", "prover", "node", "out"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--simd", action="store_true")
    parser.add_argument("--workspace", action="store_true")
    args = parser.parse_args()
    tool, prover, node, work = (p.resolve() for p in (args.tool, args.prover, args.node, args.out))
    work.mkdir(parents=True, exist_ok=True)
    source = ROOT / "examples" / ("up-stream-sse2.amber" if args.simd else "up-stream.amber")
    lock = ROOT / "examples/p2-stream-contract-set.json" if args.simd else STREAM_LOCK
    if args.workspace:
        profile = "p2" if args.simd else "p1"
        source = ROOT / "examples/workspace" / f"{profile}.json"
        lock = source.with_suffix(".contract-set.json")
    cli(tool, "check", source)

    rows = list(operations(json.loads(CORPUS.read_bytes())))
    pairs = partition_pairs(rows)
    input_path = work / "oracle-operations.json"
    frozen(input_path, rows)
    result = cli(tool, "oracle-up", input_path)
    assert result["proof"] == "unknown" and result["test"] == "not_run"
    reference = result["detail"]
    linux = sys.platform.startswith("linux") and platform.machine() in ("x86_64", "AMD64")
    stats = {}

    for target, artifact in [("x86-64-linux", work / "up-stream.elf"), ("wasm32-core", work / "up-stream.wasm")]:
        result = cli(tool, "build", source, target, artifact)
        assert result["proof"] == "unknown" and result["test"] == "not_run"
        layout = sidecar(artifact, ".layout.json")
        proof = sidecar(artifact, ".proof.json")
        verified = cli(tool, "verify", artifact, layout, lock, prover, proof)
        assert verified["proof"] == "verified" and verified["test"] == "not_run"
        checked = cli(tool, "audit", artifact, layout, lock, proof)
        minimum = 9684 if args.simd and target == "x86-64-linux" else 8538
        assert checked["proof"] == "verified" and checked["detail"]["obligations"] >= minimum
        model = cli(tool, "model-up", artifact, layout, lock, input_path)["detail"]
        for row in model["observations"]:
            row["workspace"] = row.pop("state") or [0xa5] * model["workspace_size"]
        compare(reference, model, rows)
        compare_partitions(model, pairs)
        receipt(artifact, target, "model", "amber-model", platform.platform(), checked["detail"]["binding"], input_path, model, lock)
        stats[target] = {
            "build": result["detail"], "proof": verified["detail"], "audit": checked["detail"],
            "model_operations": len(rows), "engine": "not_run",
        }
        if target == "wasm32-core":
            runtime_input = work / "wasm-operations.json"
            frozen(runtime_input, [dict(row, max_rows=str(row["max_rows"])) if row["op"] == "init" else row for row in rows])
            engine = json.loads(execute([node, ROOT / "tests/up-stream-wasm.mjs", artifact, runtime_input]))
            runner, env = "node-webassembly", execute([node, "--version"]).decode().strip()
        elif linux:
            runtime_input = work / "native-operations.json"
            frozen(runtime_input, {"operations": rows})
            engine = json.loads(execute([sys.executable, ROOT / "tests/linux-runner.py", artifact, layout, runtime_input]))
            execute([artifact], expected=1)
            runner, env = "linux-x86-64", platform.platform()
        else:
            print("x86-64 Linux Up stream engine not_run")
            stale = sidecar(artifact, ".engine.json")
            stale.unlink(missing_ok=True)
            continue
        compare(reference, engine, rows)
        compare_partitions(engine, pairs)
        receipt(artifact, target, "engine", runner, env, checked["detail"]["binding"], input_path, engine, lock)
        stats[target]["engine"] = "passed"
        print(f"{target} Up stream: {len(rows)} operations agree in the binary model and {runner}")

    frozen(work / "measurements-and-status.json", stats)
    p1_release = linux and not args.simd
    if not args.simd and not args.workspace:
        result = cli(tool, "gate", work, lock, CORPUS, code=0 if p1_release else 1)
        assert result["test"] == ("passed" if p1_release else "not_run")
        print(f"P1 release gate: {result['test']}")
    if not args.workspace:
        negatives(tool, prover, work, source, linux and not args.simd, lock, args.simd)


def negatives(tool, prover, work, source, p1_release, policy_path, simd):
    text = source.read_text(encoding="utf-8")
    results = {}

    def mutation(name, target, before, after, *, last=False, flags=(), expected="up-stream-transition"):
        assert before in text
        head, sep, tail = text.rpartition(before) if last else text.partition(before)
        assert sep
        mutant_source = work / f"{name}.amber"
        mutant_source.write_text(head + after + tail, encoding="utf-8")
        artifact = work / (name + (".wasm" if target == "wasm32-core" else ".elf"))
        layout = sidecar(artifact, ".layout.json")
        cli(tool, "build", mutant_source, target, artifact)
        proof = work / f"{name}.proof.json"
        result = cli(tool, "verify", artifact, layout, policy_path, prover, proof, *flags, code=1)
        if expected == "call-sequence":
            assert result["proof"] == "refuted", result
            cli(tool, "replay", artifact, layout, policy_path, result["detail"]["replay"])
        else:
            assert result["proof"] in ("unsupported", "unknown"), result
        assert result["diagnostic"]["obligation"] == expected, result
        assert not proof.exists()
        results[name] = result["diagnostic"]
        return artifact

    wasm, native = "wasm32-core", "x86-64-linux"
    result = cli(tool, "audit", work / "up-stream.wasm", work / "up-stream.wasm.layout.json", LOCK,
                 work / "unavailable-proof", code=1)
    assert "stage" in result["diagnostic"]["message"]
    mutant = mutation("N05-layout-offset", wasm, "  i64.store 0\n", "  i64.store 1\n")
    stale = cli(tool, "audit", mutant, sidecar(mutant, ".layout.json"), policy_path,
                work / "up-stream.wasm.proof.json", code=1)
    assert "binding" in stale["diagnostic"]["message"]
    results["N03-stale-proof"] = stale["diagnostic"]
    mutation("N04-callee", native, "  call up_commit\n", "  call copy\n",
             last=True, expected="artifact-profile")
    mutation("N10-missing-row-init", wasm, "  local.get 0\n  i64.const 0\n  i64.store 80\n", "")
    mutation("N05-narrow-budget", native, "  mov qword [rdi], rax\n",
             "  push rbx\n  xor ebx, ebx\n  add eax, ebx\n  pop rbx\n  mov qword [rdi], rax\n")
    mutation("N10-missing-previous-update", native, "  call copy\n",
             "  nop\n", last=True, expected="call-sequence")
    mutation("N11-saved-register", native, "  pop r15\n  pop r14\n", "  pop r14\n  pop r15\n")
    mutation("N11-output-suffix", wasm, "    call up_commit\n",
             "    call up_commit\n    local.get 3\n    i32.const 7\n    i32.store8 1\n")
    mutation("N09-live-loop-proof", wasm, "    call up_commit\n", "    nop\n" * 1900 + "    call up_commit\n",
             flags=("--fuel", "1850"), expected="up-stream-termination")

    if simd:
        for name, check in [
            ("input", "  cmp eax, 16\\n  jb near scalar\\n  mov eax, dword [rsp]"),
            ("output", "  cmp eax, 16\\n  jb near scalar\\n  movzx eax, byte [r12 + 16]"),
            ("row", "  cmp eax, 16\\n  jb near scalar\\n  mov rax, qword [r12]"),
            ("budget", "  cmp rax, 16\\n  jb near scalar\\n  lea rdi, [r14 + rbx]"),
        ]:
            check = check.replace("\\n", "\n")
            mutation(f"N02-wide-without-{name}-bound", native, check, check.replace("  jb near scalar\n", ""))

    bad_lock = work / "N08-contract.lock.json"
    lock = json.loads(policy_path.read_bytes())
    lock["stream"]["step"] = "true"
    frozen(bad_lock, lock)
    file = work / "up-stream.wasm"
    layout = sidecar(file, ".layout.json")
    proof = sidecar(file, ".proof.json")
    result = cli(tool, "audit", file, layout, bad_lock, proof, code=1)
    results["N08-weakened-contract"] = result["diagnostic"]

    bad_proof = work / "N06-transition.proof.json"
    document = json.loads(proof.read_bytes())
    step = next(v for v in document["obligations"] if v["rule"]["rule"] == "checked_transition")
    step["rule"]["case"] = 100
    frozen(bad_proof, document)
    result = cli(tool, "audit", file, layout, policy_path, bad_proof, code=1)
    assert "invalid proof step" in result["diagnostic"]["message"]
    results["N06-transition-substituted"] = result["diagnostic"]

    if p1_release:
        trace_path = sidecar(file, ".engine.trace.json")
        original = trace_path.read_bytes()
        try:
            frozen(trace_path, {"observations": []})
            result = cli(tool, "gate", work, policy_path, CORPUS, code=1)
            assert result["test"] == "not_run"
            results["N14-altered-receipt-trace"] = result["diagnostic"]
        finally:
            trace_path.write_bytes(original)
    frozen(work / "negative-results.json", results)

def compare(reference, engine, rows):
    assert engine["workspace_size"] == reference["workspace_size"]
    assert engine["workspace_alignment"] == reference["workspace_alignment"]
    for index, (expected, actual) in enumerate(zip(reference["observations"], engine["observations"], strict=True)):
        expected = expected.copy()
        expected["workspace"] = workspace_bytes(expected.pop("state"), engine["workspace_size"])
        assert actual == expected, (index, rows[index], expected, actual)


if __name__ == "__main__":
    main()
