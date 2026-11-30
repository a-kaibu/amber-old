import json
import math
import os
from pathlib import Path
import random
import subprocess
import sys
import tempfile


amber, wasmtime, component, node = (str(Path(value).resolve()) for value in sys.argv[1:5])
native = [amber]
wasi = [wasmtime, "run", "--dir", ".", component]
windows = sys.platform == "win32"
target = "x86_64-windows" if windows else "x86_64-linux"
environment = {**os.environ, "PATH": ""}


def invoke(host, *arguments, request=None, error=None):
    command = [*host, *(arg.as_posix() if isinstance(arg, Path) else arg for arg in arguments)]
    result = subprocess.run(command, input=request, capture_output=True, env=environment, timeout=90)
    if error is not None:
        assert result.returncode == 1 and error.encode() in result.stderr, (command, result.stdout, result.stderr)
        return None
    assert result.returncode == 0, (command, result.stdout, result.stderr)
    return json.loads(result.stdout) if result.stdout else None


def call(host, name, *args, error=None):
    request = json.dumps({"function": "probe." + name, "args": args}).encode()
    return invoke(host, request=request, error=error)


source = """module probe layer app;

enum Calculation { Checked(Int, Int, Int, Int, Int, Int, Int, Int, Int, Bool, Bool) }

private fn advance(value: Int, step: Int, turns: Int) -> Int effects {}
  decreases turns;
  requires turns >= 0;
{
  return if (turns == 0) { value } else { advance(value + step, step, turns - 1) };
}

fn managed(data: String, left: Int, right: Int) -> Calculation effects {}
  requires right != 0;
{
  return Calculation.Checked(left + right, left - right, left * right, -left, left / right,
    left % right, advance(left, right, 3), text.byte(data, left), text.length(data), left == right, left < right);
}

fn gcd(left: Int, right: Int) -> Int effects {}
  ensures result >= 0;
  ensures (result == 0) == (left == 0 && right == 0);
{
  return big.gcd(left, right);
}
fn power(base: Int, exponent: Int) -> Int effects {}
  requires exponent >= 0;
{
  return big.pow(base, exponent);
}
fn modular(base: Int, exponent: Int, modulus: Int) -> Int effects {}
  requires exponent >= 0 && modulus > 0;
  ensures 0 <= result && result < modulus;
{
  return big.mod_pow(base, exponent, modulus);
}
fn remainder(value: Int, divisor: Int) -> Int effects {}
  requires value >= 0 && divisor != 0;
  ensures 0 <= result && result <= value;
{
  return value % divisor;
}
"""

with tempfile.TemporaryDirectory(prefix="stdlib-big-", dir="build") as directory:
    work = Path(directory).resolve().relative_to(Path.cwd())
    project = work / "project"
    project.mkdir()
    (project / "policy.json").write_text(
        '{"stdlib":["big"],"layers":{"app":{"depends_on":["stdlib"],"effects":[]}}}', encoding="utf-8"
    )
    (project / "probe.amber").write_text(source, encoding="utf-8")
    proof = work / "big.proof.json"
    obligations = invoke(native, "certify", project, proof)["proved"]
    assert obligations > 0 and invoke(wasi, "audit", project, proof)["certified"] == obligations

    invalid = work / "invalid.amber"
    invalid.write_text("""module invalid layer domain;
fn remainder(value: Int, divisor: Int) -> Int effects {}
  requires value == -3 && divisor == -5;
  ensures result <= value;
{
  return value % divisor;
}
""", encoding="utf-8")
    invoke(native, "check", invalid, error="contract or call obligation failed")

    exe = work / ("big.exe" if windows else "big")
    p3 = work / "big.component.wasm"
    browser = work / "big.wasm"
    invoke(native, "build", project, "--aot", "--target", target, "-o", exe)
    invoke(wasi, "build", project, "--aot", "--target", "wasm32-wasip3", "-o", p3)
    invoke(native, "build", project, "--aot", "--target", "wasm32-browser", "-o", browser)
    hosts = (
        [str(exe.resolve())],
        [wasmtime, "run", str(p3.resolve())],
        [node, "standalone/tests/browser-command.mjs", str(browser.resolve())],
    )

    random_values = random.Random(1977)
    left, right = 1, 1
    for _ in range(300):
        left, right = right, left + right
    common = (1 << 1024) + 87
    gcd_cases = (
        (0, 0), (0, -common), (common, 0), (-63, -42), (42, -63),
        (left * common, -right * common), (17 * common, 17 * common),
    )
    power_cases = (
        (0, 0), (0, 11), (-7, 1), (-3, 32), (-3, 33),
        ((1 << 127) + 25, 40), (2, 4096),
    )
    modular_cases = (
        (-13, 0, 1), (-13, 0, 20), (-13, 47, 20), (0, 31, 19),
        ((1 << 1900) + 9, (1 << 256) + 3, (1 << 1024) + 643),
        (-random_values.getrandbits(521), random_values.getrandbits(395), (1 << 521) - 1),
    )
    for host in hosts:
        for a, b in gcd_cases:
            assert call(host, "gcd", a, b) == math.gcd(a, b)
        for base, exponent in power_cases:
            assert call(host, "power", base, exponent) == pow(base, exponent)
        for base, exponent, modulus in modular_cases:
            assert call(host, "modular", base, exponent, modulus) == pow(base, exponent, modulus)
        for value, divisor in ((0, -5), (3, 100), (3, -100), (common, 11), (common, -11)):
            assert call(host, "remainder", value, divisor) == value % abs(divisor)
        # A runtime String keeps this function on the managed command ABI.
        for a, b in (
            (0, 1), (1, -3), (-1, -3), (2, 2),
            (-(1 << 62), -1), (-(1 << 62) - 1, 1), ((1 << 62) - 1, 1),
            (-(1 << 63), -1), ((1 << 63) - 1, 2), (-(1 << 63) + 3, -(1 << 63)),
            (common, -11), (-common, common - 1),
        ):
            quotient, remainder = divmod(a, abs(b))
            byte = (0, 255)[a] if 0 <= a < 2 else -1
            assert call(host, "managed", {"bytes": "00ff"}, a, b) == {
                "tag": "Checked",
                "values": [a + b, a - b, a * b, -a, quotient if b > 0 else -quotient,
                           remainder, a + 3 * b, byte, 2, a == b, a < b],
            }
        call(host, "power", 2, -1, error="E_PRECONDITION")
        call(host, "modular", 2, 3, 0, error="E_PRECONDITION")
        call(host, "modular", 2, 3, -7, error="E_PRECONDITION")

print(f"Arbitrary-precision gcd, powers and modular powers agree on native, Preview 3 and browser AOT ({obligations} audited obligations)")
