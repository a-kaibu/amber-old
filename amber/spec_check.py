import z3

from .syntax import Problem
from .verify import Domain, Verification


def analyze(project, name):
    public = project.declarations.keys() - project.properties.keys() - project.scenarios.keys()
    if name is not None and name not in public:
        raise Problem("E_SPEC_ANALYSIS", f"Unknown function declaration {name}")
    domain = Domain(project)
    names = [name] if name is not None else sorted(public)
    return {func: analyze_function(project, domain, project.implementations[func]) for func in names}


def analyze_function(project, domain, implementation):
    check = Verification(project, domain)
    signature = implementation.signature
    params = {name: check.input(name, kind) for name, kind in signature.params}
    check.solver.add(*check.input_constraints(implementation, params))
    path = z3.BoolVal(True)
    result_kind = signature.returns

    def output(label):
        value = z3.Const(label, check.sort(result_kind))
        check.solver.add(check.constraint(result_kind, value))
        if signature.syntax.external is not None:
            abi = signature.syntax.external.output
            check.solver.add(check.abi_constraint(abi, value, input_position=False))
        guarantees = z3.And(*(check.expression(clause, {**params, "result": value}, path)
                              for clause in implementation.ensures))
        return value, guarantees

    first, first_post = output("spec:first")
    check.solver.push()
    try:
        check.solver.add(z3.Not(first_post))
        restrictions = check.solver.check()
        response = {"type_only": restrictions == z3.unsat if restrictions != z3.unknown else None}
        if restrictions == z3.unknown:
            response["restriction_check"] = check.solver.reason_unknown()
    finally:
        check.solver.pop()

    second, second_post = output("spec:second")
    check.solver.add(first_post, second_post, first != second)
    uniqueness = check.solver.check()
    if uniqueness == z3.unknown:
        return {**response, "unique_result": None, "uniqueness_check": check.solver.reason_unknown()}
    if uniqueness == z3.unsat:
        return {**response, "unique_result": True}
    model = check.solver.model()
    return {
        **response,
        "unique_result": False,
        "example": {
            "arguments": {name: check.model_value(model, params[name], kind, decimal=True)
                          for name, kind in signature.params},
            "results": [check.model_value(model, value, result_kind, decimal=True) for value in (first, second)],
        },
    }
