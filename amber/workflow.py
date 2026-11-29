from contextlib import contextmanager
from pathlib import Path
import os
import stat
import tempfile

from .project import Project, digest, read_json
from .syntax import Parser, Problem, semantic
from .verify import verify


def atomic_write(path, data):
    fd, location = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.", suffix=".tmp")
    try:
        with os.fdopen(fd, "wb") as file:
            file.write(data)
        if path.exists():
            os.chmod(location, stat.S_IMODE(path.stat().st_mode))
        os.replace(location, path)
    finally:
        Path(location).unlink(missing_ok=True)


def guard(project, baseline):
    current = project.baseline()
    if not isinstance(baseline, dict) or baseline.get("schema") != current["schema"]:
        raise Problem("E_BASELINE", "Invalid baseline schema")
    changed = {}
    for key in ("modules", "types", "contracts", "scenarios", "properties", "protocols"):
        before, after = baseline.get(key), current[key]
        if not isinstance(before, dict):
            raise Problem("E_BASELINE", f"Missing baseline section {key}")
        differences = [name for name in sorted(before.keys() | after.keys()) if before.get(name) != after.get(name)]
        if differences:
            changed[key] = differences
    if baseline.get("policy") != current["policy"]:
        changed["policy"] = True
    if changed:
        raise Problem("E_BASELINE", "Protected declarations differ from the approved baseline", changes=changed)


@contextmanager
def patch_lock(root, write):
    if not write:
        yield
        return
    lock = root / ".amber-patch.lock"
    try:
        with lock.open("x", encoding="utf-8") as file:
            file.write(str(os.getpid()))
    except FileExistsError as error:
        raise Problem("E_CONCURRENT", f"Patch lock already exists at {lock}") from error
    try:
        yield
    finally:
        lock.unlink()


def capture(root, baseline_path):
    paths = {*root.glob("*.amber"), root / "policy.json", baseline_path}
    return {path: path.read_bytes() for path in paths}


def patch(root, baseline_path, candidate, *, write=False, cache=None):
    keys = {"function", "expected_body_hash", "body"}
    if not isinstance(candidate, dict) or candidate.keys() != keys or not all(isinstance(v, str) for v in candidate.values()):
        raise Problem("E_PATCH", "Patch needs function, expected_body_hash, and body strings")
    with patch_lock(root, write):
        original = capture(root, baseline_path)
        project = Project(root, check_bodies=False)
        baseline = read_json(baseline_path)
        guard(project, baseline)
        name = candidate["function"]
        signature = project.functions.get(name)
        if signature is None or signature.syntax.body is None or name in project.scenarios or name in project.properties:
            raise Problem("E_PATCH", f"Unknown patch target {name}")
        body = signature.syntax.body
        actual = digest(semantic(body))
        if actual != candidate["expected_body_hash"]:
            raise Problem("E_STALE_PATCH", f"Body changed for {name}", actual_body_hash=actual)
        module = project.modules[name.split(".")[0]]
        replacement = candidate["body"].replace("\r\n", "\n").replace("\r", "\n")
        if "\r\n" in module.source:
            replacement = replacement.replace("\n", "\r\n")
        parsed = Parser(replacement, "<patch>").replacement()
        replacement = replacement[parsed.span.start:parsed.span.end]
        source = module.source[:body.span.start] + replacement + module.source[body.span.end:]
        proposed = Project(root, {module.path: source}, check_bodies=False)
        guard(proposed, baseline)
        report = verify(Project(root, {module.path: source}), cache=cache)
        if capture(root, baseline_path) != original:
            raise Problem("E_CONCURRENT", "Project inputs changed while validating the patch")
        if write:
            bom = original[module.path].startswith(b"\xef\xbb\xbf")
            atomic_write(module.path, source.encode("utf-8-sig" if bom else "utf-8"))
        return {"function": name, "written": write, "body_hash": digest(semantic(parsed)),
                "verification": report["functions"][name]}
