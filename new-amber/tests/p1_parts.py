import argparse
import json
from pathlib import Path
import platform
import random
import sys

# The embeddable Windows Python omits the script directory in isolated mode.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from p0 import ROOT, change, checksum, cli, execute, sidecar, write


EXAMPLES = ROOT / "examples"
LOCK = EXAMPLES / "p1-parts-contract-set.json"
CORPUS = EXAMPLES / "p1-parts-corpus.json"
SOURCE = EXAMPLES / "p1-parts.amber"
LIMIT = 65536


def cases():
    corpus = json.loads(CORPUS.read_bytes())
    cap = corpus["max_length"]
    rng = random.Random(corpus["seed"])

    def buffer():
        return list(rng.randbytes(cap))

    for n in range(cap + 1):
        yield {"input": "copy", "len": n, "src": 101 if n % 2 else LIMIT - n,
               "dst": LIMIT - n if n % 2 else 203, "source": buffer(), "prior_output": buffer()}
        for commit in (False, True):
            yield {"input": "up", "commit": commit, "len": n, "filtered": buffer(),
                   "previous": buffer(), "prior_output": buffer(), "src": 101, "prev": 203, "dst": 305}
    for n in corpus["edge_lengths"]:
        for position in ("src", "prev", "dst"):
            row = {"input": "up", "commit": True, "len": n, "filtered": [255] * cap,
                   "previous": [2] * cap, "prior_output": [127] * cap,
                   "src": 101, "prev": 203, "dst": 305}
            row[position] = LIMIT - n
            yield row


def oracle(row):
    n = row["len"]
    out = row["prior_output"][n:]
    if row["input"] == "copy":
        return {"output": row["source"][:n] + out}
    previous = row["previous"]
    prefix = [(f + p) % 256 for f, p in zip(row["filtered"][:n], previous[:n], strict=True)]
    return {"output": prefix + out, "previous": prefix + previous[n:] if row["commit"] else previous}


def verify_mutants(tool, prover, artifact, target, work):
    layout = sidecar(artifact, ".layout.json")
    valid = sidecar(artifact, ".proof.json")
    native = target == "x86-64-linux"
    mutant = work / f"span-arithmetic{artifact.suffix}"
    if native:
        change(artifact, mutant, b"\x02\x02\x88\x07", b"\x90\x90\x88\x07")
    else:
        change(artifact, mutant, b"\x2d\x00\x00\x6a\x3a", b"\x2d\x00\x00\x6b\x3a")
    proof = sidecar(mutant, ".proof.json")
    failure = cli(tool, "verify", mutant, layout, LOCK, prover, proof, code=1)
    assert failure["proof"] == "refuted" and failure["diagnostic"]["obligation"] == "up_span.length-1.byte-0", failure
    replay = cli(tool, "replay", mutant, layout, LOCK, Path(failure["detail"]["replay"]))
    assert replay["detail"]["model_replayed"]
    case = replay["detail"]["input"]
    witness = work / "witness.json"
    write(witness, case)
    observed = cli(tool, "model", mutant, layout, LOCK, witness)["detail"]
    assert observed["output"] != oracle(case)["output"]
    assert cli(tool, "audit", mutant, layout, LOCK, valid, code=1)["proof"] == "error"

    wrong_call = work / f"wrong-callee{artifact.suffix}"
    if native:
        data = bytearray(artifact.read_bytes())
        entries = json.loads(layout.read_bytes())["entries"]
        at = entries["up_commit"][0] + 3
        assert data[at] == 0xe8
        data[at + 1:at + 5] = (entries["copy"][0] - at - 5).to_bytes(4, "little", signed=True)
        wrong_call.write_bytes(data)
    else:
        # The real callee and the types still match; only the input spans are swapped.
        change(artifact, wrong_call, b"\x20\x02\x20\x00\x20\x03\x10\x01",
               b"\x20\x00\x20\x02\x20\x03\x10\x01")
    call_proof = sidecar(wrong_call, ".proof.json")
    failure = cli(tool, "verify", wrong_call, layout, LOCK, prover, call_proof, code=1)
    assert failure["proof"] == "refuted" and failure["diagnostic"]["obligation"] == "call-precondition", failure
    cli(tool, "replay", wrong_call, layout, LOCK, Path(failure["detail"]["replay"]))
    assert not call_proof.exists()
    forged = work / f"forged-callee{artifact.suffix}.proof.json"
    evidence = json.loads(valid.read_bytes())
    step = next(s for s in evidence["obligations"] if s["rule"]["rule"] == "verified_callee")
    step["rule"]["role"] = "copy"
    write(forged, evidence)
    assert cli(tool, "audit", artifact, layout, LOCK, forged, code=1)["proof"] == "error"


def main():
    parser = argparse.ArgumentParser()
    for name in ("tool", "prover", "node", "out"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    args = parser.parse_args()
    tool, prover, node, work = (path.resolve() for path in (args.tool, args.prover, args.node, args.out))
    work.mkdir(parents=True, exist_ok=True)
    assert checksum(CORPUS) == json.loads(LOCK.read_bytes())["test_corpus"]
    cli(tool, "check", SOURCE)
    rows = list(cases())
    inputs = work / "runtime-inputs.json"
    write(inputs, {"cases": rows})
    expected = [oracle(row) for row in rows]
    linux = sys.platform.startswith("linux") and platform.machine() in ("x86_64", "AMD64")
    measurements = []
    for target, extension in (("x86-64-linux", "elf"), ("wasm32-core", "wasm")):
        artifact = work / f"p1-parts.{extension}"
        build = cli(tool, "build", SOURCE, target, artifact)
        layout = sidecar(artifact, ".layout.json")
        proof = sidecar(artifact, ".proof.json")
        verify = cli(tool, "verify", artifact, layout, LOCK, prover, proof)
        assert verify["proof"] == "verified" and verify["test"] == "not_run"
        audit = cli(tool, "audit", artifact, layout, LOCK, proof)
        assert audit["proof"] == "verified"
        assert audit["detail"]["obligations"] == (8452 if extension == "elf" else 8451)
        for row, answer in zip(rows, expected, strict=True):
            case = work / "model-input.json"
            write(case, {key: val for key, val in row.items() if key not in ("src", "dst", "prev")})
            assert cli(tool, "model", artifact, layout, LOCK, case)["detail"] == answer
        verify_mutants(tool, prover, artifact, target, work)
        engine = "not_run"
        if extension == "wasm":
            assert json.loads(execute([node, ROOT / "tests/wasm-runner.mjs", artifact, inputs])) == expected
            engine = "passed"
        elif linux:
            assert json.loads(execute([sys.executable, ROOT / "tests/linux-runner.py", artifact, layout, inputs])) == expected
            engine = "passed"
        measurements.append({"target": target, "build": build["detail"], "verify": verify["detail"],
                             "audit": audit["detail"], "proof_size": proof.stat().st_size,
                             "model_cases": len(rows), "engine": engine})
        print(f"{target}: {audit['detail']['obligations']} obligations, {len(rows)} model cases, engine {engine}")
    release = cli(tool, "gate", work, LOCK, CORPUS, code=1)
    assert release["test"] == "not_run" and "stream" in release["diagnostic"]["message"]
    write(work / "measurements-and-status.json", measurements)


if __name__ == "__main__":
    main()
