import json
import os
import pathlib
import subprocess
import sys
import tempfile


amber, wasmtime, component = sys.argv[1:4]
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]


def invoke(host, *arguments, request=None, success=True):
    result = subprocess.run(
        [*host, *map(str, arguments)],
        input=request, capture_output=True, timeout=60,
        env={**os.environ, "PATH": ""},
    )
    assert (result.returncode == 0) == success, (host, arguments, result)
    return result


def input_for(number, function="main", **extra):
    return json.dumps(dict(function=function, args=[number], **extra)).encode()


with tempfile.TemporaryDirectory(prefix="integer-command-", dir="build") as directory:
    work = pathlib.Path(directory)
    if work.is_absolute():
        work = work.relative_to(pathlib.Path.cwd())
    source = work / "command.amber"
    source.write_text("""module command layer app;
type Sample = Int where self >= -200 && self <= 200;
private fn increase(value: Int) -> Int effects {} { return value + 1; }
fn main(value: Sample) -> Int effects {}
    requires value >= -100;
    ensures result == (value + 1) * 2;
{ return increase(value) * 2; }
""")
    cache = work / "cache"
    machine = work / "machine"
    cross = work / "cross"
    options = ("--target", "x86_64-linux", "--artifact-cache", cache)
    invoke(native, "build", source, "--aot", *options, "-o", machine)
    invoke(wasi, "build", source, "--aot", "--target", "x86_64-linux", "-o", cross)
    assert cross.read_bytes() == machine.read_bytes()
    assert machine.read_bytes().startswith(b"\x7fELF")
    assert b"amber-application-v1" not in machine.read_bytes()

    fallback = work / "normal"
    invoke(native, "build", source, *options, "-o", fallback)
    assert b"amber-application-v1" in fallback.read_bytes()
    for number in [-100, -99, -1, 0, 1, 199, 200]:
        request = input_for(number)
        oracle = invoke([fallback], request=request).stdout
        assert invoke([machine], request=request).stdout == oracle == f"{(number + 1) * 2}\n".encode()
    reversed_keys = b'{"a\\u0072gs":[-4],"function":"m\\u0061in"}' + b" " * 30000
    assert invoke([machine], request=reversed_keys).stdout == b"-6\n"
    assert json.loads(invoke([fallback], request=input_for(4, trace=True)).stdout)["result"] == 10
    for seed in [None, 0, 12, 4294967295]:
        request = input_for(4, seed=seed, trace=True)
        assert invoke([machine], request=request).stdout == invoke([fallback], request=request).stdout

    for number in [-101, -201, 201, 9223372036854775807]:
        denied = invoke([machine], request=input_for(number), success=False)
        assert b"E_PRECONDITION" in denied.stderr, denied.stderr
        assert not denied.stdout
    invalid = [
        b"", b"[]", b'{"args":[0]}', b'{"args":[1,2],"function":"main"}',
        b'{"args":[1.0],"function":"main"}', b'{"args":[1e0],"function":"main"}',
        b'{"args":[01],"function":"main"}', b'{"args":[- 1],"function":"main"}',
        b'{"function":"other","args":[1]}', b'{"function":"main","args":[1],"args":[2]}',
        b'{"function":"main","args":[1],}', b'{"function":"main","args":[1]}[]',
        b'{"function":"main","args":[9223372036854775808]}',
        b'{"function":"main","args":[-9223372036854775809]}',
        b'{"function":"main","args":[1],"seed":4294967296}',
        b'{"function":"main","args":[1],"trace":null}',
    ]
    for request in invalid:
        result = invoke([machine], request=request, success=False)
        assert b"E_INPUT" in result.stderr and not result.stdout, (request, result)

    project = work / "identity"
    project.mkdir()
    (project / "policy.json").write_text('{"layers":{"app":{"depends_on":[],"effects":[]}}}')
    full = project / "main.amber"
    definition = """module wide layer app;
fn main(input: Int) -> Int effects {}
    requires input >= -9223372036854775808 && input <= 9223372036854775807;
{ return input; }
"""
    full.write_text(definition)
    invoke(native, "build", project, "--aot", "-o", machine)
    for number in [-9223372036854775808, -1, 0, 9223372036854775807]:
        request = input_for(number, "wide.main")
        assert invoke([machine], request=request).stdout == f"{number}\n".encode()
    for incompatible in [
        definition.replace("return input;", "return input + 1;"),
        definition.replace("input >= -9223372036854775808 && input <= 9223372036854775807", "true"),
        definition.replace("input >= -9223372036854775808 && input <= 9223372036854775807", "input == 1 || input == 3"),
    ]:
        full.write_text(incompatible)
        result = invoke(native, "build", project, "--aot", "-o", work / "invalid", success=False)
        assert b"E_AOT_" in result.stderr and not (work / "invalid").exists(), result

print("Amber linked and executed verified integer commands without embedded IR")
