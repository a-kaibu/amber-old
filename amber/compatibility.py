import z3

from .syntax import Problem
from .verify import Domain, Verification, verify


def conjunction(check, clauses, scope):
    path = z3.BoolVal(True)
    return z3.And(*(check.expression(clause, scope, path) for clause in clauses))


def probe(check, condition, guarantee, code, message, span):
    try:
        check.prove(condition, guarantee, code, message, span)
    except Problem as error:
        return error.data
    return None


def compare(previous, current):
    """Check whether previously verified callers may rely on the new contracts."""
    verify(previous)
    verify(current)
    old = previous.baseline()
    new = current.baseline()
    changes = {}
    for section in ("modules", "types", "protocols"):
        revised = sorted(name for name in old[section] if old[section][name] != new[section].get(name))
        if revised:
            changes[section] = revised
    if old["policy"] != new["policy"]:
        changes["policy"] = True
    if changes:
        return {"compatible": False, "structural_changes": changes, "functions": {}}

    domain = Domain(current, previous)
    functions = {
        name: compare_function(previous.implementations[name], current.implementations.get(name), current, domain)
        for name in sorted(previous.declarations.keys() - previous.scenarios.keys() - previous.properties.keys())
    }
    return {"compatible": all(entry["compatible"] for entry in functions.values()),
            "structural_changes": {}, "functions": functions}


def compare_function(previous, current, project, domain):
    if current is None:
        return {"compatible": False, "diagnostics": [{"code": "E_REMOVED_FUNCTION"}]}
    old, new = previous.signature, current.signature
    if (len(old.type_arguments) != len(new.type_arguments)
            or tuple(kind for _, kind in old.params) != tuple(kind for _, kind in new.params)
            or old.returns != new.returns):
        return {"compatible": False, "diagnostics": [{"code": "E_CHANGED_SIGNATURE"}]}
    diagnostics = []
    if not new.effects <= old.effects:
        diagnostics.append({"code": "E_ADDED_EFFECTS", "added": sorted(new.effects - old.effects)})

    check = Verification(project, domain)
    arguments = [check.input(f"arg[{index}]", kind) for index, (_, kind) in enumerate(old.params)]
    old_inputs = {name: value for (name, _), value in zip(old.params, arguments)}
    new_inputs = {name: value for (name, _), value in zip(new.params, arguments)}
    for (_, kind), value in zip(old.params, arguments):
        check.solver.add(check.constraint(kind, value))
    old_pre = conjunction(check, previous.requires, old_inputs)
    new_pre = conjunction(check, current.requires, new_inputs)
    pre = probe(check, old_pre, new_pre, "E_STRONGER_PRECONDITION",
                "Previously valid input may fail the new precondition", new.syntax.span)
    if pre is not None:
        diagnostics.append(pre)

    result = check.input("result", old.returns)
    check.solver.add(check.constraint(old.returns, result))
    old_post = conjunction(check, previous.ensures, {**old_inputs, "result": result})
    new_post = conjunction(check, current.ensures, {**new_inputs, "result": result})
    post = probe(check, z3.And(old_pre, new_pre, new_post), old_post, "E_WEAKER_POSTCONDITION",
                 "New postcondition may permit a result outside the old guarantee", new.syntax.span)
    if post is not None:
        diagnostics.append(post)
    return {"compatible": not diagnostics, "parameters": [name for name, _ in old.params],
            "diagnostics": diagnostics}
