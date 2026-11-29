from dataclasses import dataclass
from itertools import zip_longest

import z3

from .runtime import Simulation
from .syntax import Problem
from .verify import Domain, Verification


INTEGER_EXAMPLES = (0, 1, -1, 2, -2, 127, 128, -128, 2**31 - 1, 2**31, -(2**31), 2**63 - 1, 2**64 - 1)


@dataclass(frozen=True)
class Case:
    function: str
    arguments: list
    seed: int

    def run(self, project):
        result = Simulation(project, self.seed).entry(self.function, self.arguments)
        return {"property": self.function, "arguments": self.arguments, "execution": result}


def expression_nodes(expressions):
    visited = set()
    pending = list(reversed(expressions))
    while pending:
        node = pending.pop()
        if node.get_id() in visited:
            continue
        visited.add(node.get_id())
        yield node
        pending.extend(reversed(node.children()))


class InputGenerator:
    def __init__(self, project, domain, name):
        self.implementation = project.implementations[name]
        self.params = self.implementation.signature.params
        self.check = Verification(project, domain)
        self.domain = domain
        self.scope = {name: self.check.input(name, kind) for name, kind in self.params}
        self.constraints = self.check.input_constraints(self.implementation, self.scope)
        self.context = z3.Context()
        self.solver = z3.Solver(ctx=self.context)
        self.solver.set(timeout=3000, random_seed=0)
        self.solver.add(*(condition.translate(self.context) for condition in self.constraints))
        self.inputs_in_context = {name: value.translate(self.context) for name, value in self.scope.items()}

    def field_hints(self, value, kind, examples, guard):
        if kind == "Bool":
            yield z3.And(guard, z3.Not(value))
            yield z3.And(guard, value)
        elif kind in self.domain.enums:
            selected_fields = []
            for tag, fields in self.domain.enums[kind].items():
                _, recognizes, getters = self.domain.variants[kind, tag]
                selected = z3.And(guard, recognizes(value))
                yield selected
                for getter, field in zip(getters, fields):
                    selected_fields.append(self.field_hints(getter(value), field, examples, selected))
            for row in zip_longest(*selected_fields):
                yield from (hint for hint in row if hint is not None)
        else:
            for example in examples:
                yield z3.And(guard, value == example)

    def hints(self):
        examples = dict.fromkeys(INTEGER_EXAMPLES)
        inequalities = []
        for node in expression_nodes(self.constraints):
            if z3.is_int_value(node):
                number = node.as_long()
                examples.update(dict.fromkeys((number, number - 1, number + 1)))
            elif z3.is_app(node) and node.decl().kind() in {z3.Z3_OP_LE, z3.Z3_OP_GE, z3.Z3_OP_LT, z3.Z3_OP_GT}:
                left, right = node.children()
                if z3.is_int(left) and z3.is_int(right):
                    inequalities.append(iter((left == right, left == right + 1, left + 1 == right)))
        inputs = [self.field_hints(self.scope[name], kind, examples, z3.BoolVal(True))
                  for name, kind in self.params]
        for row in zip_longest(*inequalities, *inputs):
            yield from (hint for hint in row if hint is not None)

    def solve(self, hint):
        solver = self.solver
        solver.push()
        try:
            if hint is not None:
                solver.add(hint.translate(self.context))
            status = solver.check()
            if status == z3.unknown and hint is None:
                raise Problem("E_PROPERTY_UNKNOWN", "SMT could not enumerate another input",
                              self.implementation.signature.syntax.span, reason=solver.reason_unknown())
            if status != z3.sat:
                return None
            model = solver.model()
            arguments = [self.check.model_value(model, self.inputs_in_context[name], kind) for name, kind in self.params]
            differences = [value != model.eval(value, model_completion=True)
                           for value in self.inputs_in_context.values()]
            blocking = z3.Or(*differences) if differences else z3.BoolVal(False, ctx=self.context)
        finally:
            solver.pop()
        solver.add(blocking)
        return arguments

    def inputs(self):
        seen_hints = set()
        for hint in self.hints():
            identity = hint.sexpr()
            if identity not in seen_hints:
                seen_hints.add(identity)
                result = self.solve(hint)
                if result is not None:
                    yield result
        while (result := self.solve(None)) is not None:
            yield result


def run_property(project, domain, name):
    if name not in project.properties:
        raise Problem("E_PROPERTY", f"Unknown property {name}")
    count = project.properties[name].cases
    tested = 0
    for arguments in InputGenerator(project, domain, name).inputs():
        case = Case(name, arguments, tested)
        tested += 1
        result = case.run(project)
        if result["execution"]["result"] is False:
            return {"ok": False, "tested": tested, "first_failure": result}
        if tested == count:
            break
    return {"ok": True, "tested": tested, "domain_exhausted": tested < count}


def replay_property(project, recording, name):
    if (type(recording) is not dict or recording.keys() != {"property", "arguments", "seed"}
            or type(recording["property"]) is not str or recording["property"] not in project.properties
            or (name is not None and name != recording["property"])):
        raise Problem("E_PROPERTY_REPLAY", "Expected a regression input for this Amber property")
    case = Case(recording["property"], recording["arguments"], recording["seed"])
    result = case.run(project)
    return {"ok": result["execution"]["result"], "tested": 1, "replayed": result}
