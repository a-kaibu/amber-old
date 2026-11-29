import argparse
import json
from pathlib import Path
import sys

from .certificates import audit, certify
from .go import Emitter, compile_native
from .faults import normalize_faults, scenario_faults
from .compatibility import compare
from .project import Project, digest, read_json
from .proof_cache import ProofCache
from .properties import replay_property, run_property
from .runtime import Simulation
from .spec_check import analyze
from .syntax import Problem
from .translation import validate_go
from .verify import Domain, verify
from .workflow import atomic_write, guard, patch


def serialize(value):
    return json.dumps(value, ensure_ascii=True, indent=2, sort_keys=True) + "\n"


def parser():
    cli = argparse.ArgumentParser(prog="amber", description="Amber language toolchain")
    cli.add_argument("--json", action="store_true", help="emit diagnostics as JSON")
    commands = cli.add_subparsers(dest="command", required=True)
    for command, description in (
        ("check", "type-check and verify contracts with SMT"),
        ("lint", "check the parser, types, effects, and architecture without SMT"),
        ("inspect", "show typed IR, call graph, and body hashes"),
        ("run", "verify and evaluate an Amber function"),
        ("sweep", "run a Bool scenario across deterministic scheduler seeds"),
        ("simulate", "run a simulation declaration with its source-defined fault plan"),
        ("test", "generate typed property inputs or replay a recorded regression"),
        ("spec-check", "look for contracts that permit different results for the same input"),
        ("protocols", "verify finite linear protocols and report reachable states"),
        ("build", "verify and emit a standalone Go program"),
        ("validate-go", "check generated Go results, runtime safety, and effect traces"),
        ("snapshot", "record verified signatures, contracts, types, and architecture"),
        ("gate", "compare protected declarations and verify the current project"),
        ("patch", "validate or apply a body-only replacement"),
        ("compare", "check whether an updated project preserves previous contracts"),
        ("certify", "produce independently checkable proofs and witnesses"),
        ("audit", "check an Amber proof artifact without calling the SMT solver"),
    ):
        sub = commands.add_parser(command, help=description)
        sub.add_argument("project", type=Path, help="directory containing Amber modules and policy.json")
        if command in {"snapshot", "gate", "patch"}:
            sub.add_argument("--baseline", type=Path, required=True)
        if command in {"check", "gate", "build", "patch"}:
            flags = sub.add_mutually_exclusive_group() if command == "gate" else sub
            flags.add_argument("--cache", type=Path, help="reuse independently checked verification conditions")
            if command == "gate":
                flags.add_argument("--certificate", type=Path, help="require strict independent evidence instead of SMT solving")
        if command == "patch":
            sub.add_argument("candidate", type=Path)
            sub.add_argument("--write", action="store_true")
        if command == "compare":
            sub.add_argument("previous", type=Path, help="previously approved project directory")
        if command in {"certify", "audit"}:
            sub.add_argument("--strict", action="store_true", help="require independent evidence for every obligation")
        if command == "certify":
            sub.add_argument("-o", "--output", type=Path, required=True)
        if command == "audit":
            sub.add_argument("certificate", type=Path)
        if command == "build":
            sub.add_argument("-o", "--output", type=Path, required=True)
            sub.add_argument("--binary", type=Path, help="also compile the generated Go source to this executable")
            sub.add_argument("--validate-go", action="store_true",
                             help="require translation validation for every emitted Amber function")
        if command == "validate-go":
            sub.add_argument("source", type=Path, help="generated Go source to check")
            sub.add_argument("--strict", action="store_true", help="reject unverified functions")
        if command in {"run", "sweep"}:
            sub.add_argument("function")
            sub.add_argument("--args", default="[]", help="JSON array of function arguments")
            sub.add_argument("--faults", help="JSON distributed fault plan or array of failed write indices")
        if command == "run":
            sub.add_argument("--seed", type=int)
            sub.add_argument("--replay", "--foreign-trace", type=Path,
                             help="replay a run's seed, injected faults, trace, and Go calls")
        if command == "sweep":
            sub.add_argument("--start-seed", type=int, default=0)
            sub.add_argument("--seeds", type=int, default=100)
        if command == "simulate":
            sub.add_argument("function", nargs="?", help="qualified simulation name, or all simulations when omitted")
        if command == "test":
            sub.add_argument("function", nargs="?", help="qualified property name, or all properties when omitted")
            mode = sub.add_mutually_exclusive_group()
            mode.add_argument("--record", type=Path, help="save the first failing property input")
            mode.add_argument("--replay", type=Path, help="test the current implementation against a recorded input")
        if command == "spec-check":
            sub.add_argument("function", nargs="?", help="qualified declaration name, or all functions when omitted")
        if command in {"sweep", "simulate"}:
            sub.add_argument("--record", type=Path, help="save the first failing run for replay")
    return cli


def json_argument(raw):
    try:
        return json.loads(raw)
    except ValueError as error:
        raise Problem("E_INPUT", f"Invalid argument JSON: {error}") from error


def command_faults(raw):
    plan = json_argument(raw)
    return normalize_faults({"write": plan} if isinstance(plan, list) else plan)


def run(project, args):
    values = json_argument(args.args)
    recording = read_json(args.replay) if args.replay else None
    if args.replay and (
        not isinstance(recording, dict) or not isinstance(recording.get("trace"), list)
        or not all(isinstance(event, dict) and isinstance(event.get("call"), str) for event in recording["trace"])
        or type(recording.get("seed")) is not int or "result" not in recording
    ):
        raise Problem("E_REPLAY", "Expected a run recording with seed, result, and trace")
    seed = args.seed if args.seed is not None else (recording["seed"] if recording else 1)
    faults = command_faults(args.faults) if args.faults is not None else normalize_faults(
        recording.get("faults", {}) if recording else {}
    )
    foreign = {name for name, sig in project.declarations.items() if sig.syntax.external}
    events = [event for event in recording["trace"] if event["call"] in foreign] if recording else None
    output = Simulation(project, seed, events, faults=faults).entry(args.function, values)
    if recording is not None and serialize(output) != serialize(recording):
        raise Problem("E_REPLAY", "Evaluation differs from the recorded result or effect trace")
    return output


def sweep(project, name, values, start_seed, seeds, faults, record):
    signature = project.functions.get(name)
    if signature is None or not signature.executable or signature.returns != "Bool":
        raise Problem("E_INPUT", "A sweep scenario must be a runnable function returning Bool")
    if seeds < 1 or start_seed < 0 or start_seed + seeds > 2**32:
        raise Problem("E_INPUT", "Sweep seed range must be nonempty and stay within unsigned 32-bit values")
    for count, seed in enumerate(range(start_seed, start_seed + seeds), 1):
        output = Simulation(project, seed, faults=faults).entry(name, values)
        if not output["result"]:
            if record:
                record.parent.mkdir(parents=True, exist_ok=True)
                atomic_write(record, serialize(output).encode("utf-8"))
            return {"ok": False, "tested": count, "first_failure": output}
    return {"ok": True, "tested": seeds}


def simulate(project, name, record):
    if name is not None:
        scenario = project.scenarios.get(name)
        if scenario is None:
            raise Problem("E_SIMULATION", f"Unknown simulation {name}")
        return sweep(project, name, [], 0, scenario.seeds, scenario_faults(scenario), record)
    results = {}
    for name in sorted(project.scenarios):
        results[name] = simulate(project, name, record)
        if not results[name]["ok"]:
            return {"ok": False, "failed": name, "scenarios": results}
    return {"ok": True, "scenarios": results}


def test_properties(project, args):
    if args.replay is not None:
        return replay_property(project, read_json(args.replay), args.function)
    domain = Domain(project)
    names = [args.function] if args.function is not None else sorted(project.properties)
    results = {}
    for name in names:
        result = run_property(project, domain, name)
        results[name] = result
        if not result["ok"]:
            if args.record is not None:
                failure = result["first_failure"]
                record = {"property": name, "arguments": failure["arguments"], "seed": failure["execution"]["seed"]}
                args.record.parent.mkdir(parents=True, exist_ok=True)
                atomic_write(args.record, serialize(record).encode("utf-8"))
            return result if args.function else {"ok": False, "failed": name, "properties": results}
    return results[args.function] if args.function else {"ok": True, "properties": results}


def execute(args):
    command = args.command
    cache_path = getattr(args, "cache", None)
    cache = ProofCache(cache_path) if cache_path is not None else None
    if command == "patch":
        response = patch(args.project, args.baseline, read_json(args.candidate), write=args.write, cache=cache)
        if cache is not None:
            response["cache"] = cache.statistics()
        return response
    if command == "compare":
        return compare(Project(args.previous), Project(args.project))
    if command == "inspect":
        return Project(args.project, check_bodies=False).inspect()
    if command == "audit":
        return audit(Project(args.project), read_json(args.certificate), strict=args.strict)
    if command == "certify":
        certificate, report = certify(Project(args.project), strict=args.strict)
        args.output.parent.mkdir(parents=True, exist_ok=True)
        atomic_write(args.output, serialize(certificate).encode("utf-8"))
        return {**report, "output": str(args.output)}
    if command == "gate":
        baseline = read_json(args.baseline)
        guard(Project(args.project, check_bodies=False), baseline)
        project = Project(args.project)
        guard(project, baseline)
        if args.certificate:
            return audit(project, read_json(args.certificate), strict=True)
    else:
        project = Project(args.project)
    if command == "lint":
        return {"functions": len(project.declarations), "types": len(project.types),
                "dependencies": [list(edge) for edge in sorted(project.dependencies)]}
    report = verify(project, cache=cache)
    if command == "validate-go":
        return validate_go(project, args.source.read_bytes().decode("utf-8"), strict=args.strict, verification=report)
    if command == "build":
        if args.output.suffix.lower() != ".go":
            raise Problem("E_OUTPUT", "Go output path must end in .go")
        args.output.parent.mkdir(parents=True, exist_ok=True)
        source = Emitter(project).source()
        translation = validate_go(project, source, strict=True, verification=report) if args.validate_go else None
        if args.binary:
            if args.binary.resolve() == args.output.resolve():
                raise Problem("E_OUTPUT", "Go source and native executable need different output paths")
            compile_native(project, source, args.binary)
        atomic_write(args.output, source.encode("utf-8"))
        count = sum(signature.executable for signature in project.functions.values())
        response = {"output": str(args.output), "functions": count, "verification_hash": digest(report)}
        if args.binary:
            response["binary"] = str(args.binary)
        if cache is not None:
            response["cache"] = cache.statistics()
        if translation is not None:
            response["translation"] = translation
        return response
    if command == "run":
        return run(project, args)
    if command == "sweep":
        faults = command_faults(args.faults) if args.faults is not None else {}
        return sweep(project, args.function, json_argument(args.args), args.start_seed, args.seeds, faults, args.record)
    if command == "simulate":
        return simulate(project, args.function, args.record)
    if command == "test":
        return test_properties(project, args)
    if command == "spec-check":
        return {"functions": analyze(project, args.function)}
    if command == "protocols":
        return {"protocols": report["protocols"]}
    if command == "snapshot":
        if args.baseline.exists():
            raise Problem("E_BASELINE", "Baseline output already exists. Choose a new path for review.")
        with args.baseline.open("xb") as file:
            file.write(serialize(project.baseline()).encode("utf-8"))
        return {"baseline": str(args.baseline), "digest": digest(project.baseline())}
    return {**report, "cache": cache.statistics()} if cache is not None else report


def main():
    # Amber integers can grow beyond Python's default decimal conversion limit.
    sys.set_int_max_str_digits(0)
    args = parser().parse_args()
    try:
        response = execute(args)
    except (OSError, UnicodeError, RecursionError) as error:
        code = "E_DEPTH" if isinstance(error, RecursionError) else "E_IO"
        return diagnostic(args, {"code": code, "message": str(error)})
    except Problem as error:
        return diagnostic(args, error.data)
    sys.stdout.write(serialize(response))
    if args.command == "compare":
        return 0 if response["compatible"] else 1
    if args.command in {"sweep", "simulate", "test"}:
        return 0 if response["ok"] else 1
    return 0


def diagnostic(args, error):
    if args.json:
        sys.stderr.write(serialize(error))
    else:
        location = error.get("location", {})
        if location:
            sys.stderr.write(f'{location["file"]}:{location["line"]}:{location["column"]}: ')
        sys.stderr.write(f'{error["code"]}: {error["message"]}\n')
        details = {key: value for key, value in error.items() if key not in {"code", "message", "location"}}
        if details:
            sys.stderr.write(serialize(details))
    return 1


if __name__ == "__main__":
    sys.exit(main())
