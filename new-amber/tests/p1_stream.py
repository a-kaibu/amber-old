import argparse
import json
from pathlib import Path
import platform
import random
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from p0 import LOCK, ROOT, cli, execute, sidecar, write


def init(width, max_rows):
    return {"op": "init", "width": width, "max_rows": max_rows}


def step(data, capacity, final=False):
    return {"op": "step", "input": list(data), "output": [109] * capacity, "final_input": final}


def operations():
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

    random_bytes = random.Random(130100)
    for width in range(1, 65):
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


def workspace_bytes(state, size):
    if state is None:
        return [0xa5] * size
    data = bytearray(size)
    data[0:8] = state["budget"].to_bytes(8, "little")
    data[8:16] = state["total"].to_bytes(8, "little")
    data[16:19] = [state["width"], state["col"], ["active", "done", "failed"].index(state["phase"])]
    data[24:88] = bytes(state["previous_row"])
    return list(data)


def main():
    parser = argparse.ArgumentParser()
    for name in ("tool", "node", "out"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    args = parser.parse_args()
    tool, node, work = (p.resolve() for p in (args.tool, args.node, args.out))
    work.mkdir(parents=True, exist_ok=True)
    source = ROOT / "examples/up-stream.amber"
    cli(tool, "check", source)
    result = cli(tool, "build", source, "wasm32-core", work / "up-stream.wasm")
    assert result["proof"] == "unknown" and result["test"] == "not_run"
    native = work / "up-stream.elf"
    result = cli(tool, "build", source, "x86-64-linux", native)
    assert result["proof"] == "unknown" and result["test"] == "not_run"

    rows = list(operations())
    model_input = work / "oracle-operations.json"
    write(model_input, rows)
    result = cli(tool, "oracle-up", model_input)
    assert result["proof"] == "unknown" and result["test"] == "not_run"
    reference = result["detail"]

    runtime_input = work / "wasm-operations.json"
    write(runtime_input, [
        dict(row, max_rows=str(row["max_rows"])) if row["op"] == "init" else row for row in rows
    ])
    artifact = work / "up-stream.wasm"
    engine = json.loads(execute([node, ROOT / "tests/up-stream-wasm.mjs", artifact, runtime_input]))
    compare(reference, engine, rows)
    write(work / "observations-wasm.json", engine)
    print(f"core Wasm Up stream: {len(rows)} operations matched the reference contract and physical state")
    if sys.platform.startswith("linux") and platform.machine() in ("x86_64", "AMD64"):
        native_input = work / "native-operations.json"
        write(native_input, {"operations": rows})
        engine = json.loads(execute([sys.executable, ROOT / "tests/linux-runner.py", native,
                                     sidecar(native, ".layout.json"), native_input]))
        compare(reference, engine, rows)
        write(work / "observations-linux.json", engine)
        execute([native], expected=1)
        print(f"x86-64 Linux Up stream: {len(rows)} operations matched the reference contract and physical state")
    else:
        print("x86-64 Linux Up stream execution not_run")

    # A component-only lock cannot approve an artifact with extra stream functions.
    for candidate in (artifact, native):
        failure = cli(tool, "audit", candidate, sidecar(candidate, ".layout.json"), LOCK,
                      work / "unavailable-proof", code=1)
        assert "stage" in failure["diagnostic"]["message"]


def compare(reference, engine, rows):
    assert engine["workspace_size"] == reference["workspace_size"]
    assert engine["workspace_alignment"] == reference["workspace_alignment"]
    for index, (expected, actual) in enumerate(zip(reference["observations"], engine["observations"], strict=True)):
        expected = expected.copy()
        expected["workspace"] = workspace_bytes(expected.pop("state"), engine["workspace_size"])
        assert actual == expected, (index, rows[index], expected, actual)


if __name__ == "__main__":
    main()
