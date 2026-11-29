from dataclasses import dataclass
from collections import defaultdict

import z3

from .project import BUILTINS


@dataclass(frozen=True)
class Event:
    operation: str
    guard: object
    index: object
    arguments: tuple


class EffectOracle:
    """Share abstract runtime responses between the compared executions."""

    def __init__(self, project, domain):
        self.domain = domain
        self.functions = {}
        integer = z3.IntSort()
        self.schedule_choice = z3.Function("runtime:schedule_choice", integer, integer, integer, integer, z3.BoolSort())
        self.operations = {**BUILTINS, **{
            name: ("Foreign", sig.params, sig.returns)
            for name, sig in project.functions.items() if sig.syntax.external is not None
        }}

    def response(self, operation, index, arguments):
        if operation not in self.functions:
            _, params, result = self.operations[operation]
            self.functions[operation] = z3.Function(
                f"runtime:{operation}", z3.IntSort(), *(self.domain.sort(kind) for _, kind in params),
                self.domain.sort(result),
            )
        return self.functions[operation](index, *arguments)


class EffectTrace:
    def __init__(self, oracle):
        self.oracle = oracle
        self.index = z3.IntVal(0)
        self.groups = z3.IntVal(0)
        self.events = []

    def call(self, operation, arguments, path):
        result = self.oracle.response(operation, self.index, arguments)
        self.record(operation, arguments, path)
        return result

    def record(self, operation, arguments, path):
        self.events.append(Event(operation, path, self.index, tuple(arguments)))
        self.index = z3.simplify(self.index + z3.If(path, 1, 0))

    def new_group(self, path):
        group = self.groups
        self.groups = z3.simplify(group + z3.If(path, 1, 0))
        return group

    def choose(self, group, first, second):
        return self.oracle.schedule_choice(self.index, group, first, second)

    def equivalent(self, other):
        same = [self.index == other.index]
        by_operation = defaultdict(list)
        by_position = defaultdict(list)
        symbolic = defaultdict(list)
        for event in other.events:
            by_operation[event.operation].append(event)
            if z3.is_int_value(event.index):
                by_position[event.operation, event.index.as_long()].append(event)
            else:
                symbolic[event.operation].append(event)
        for event in self.events:
            if z3.is_int_value(event.index):
                possible = by_position[event.operation, event.index.as_long()] + symbolic[event.operation]
            else:
                possible = by_operation[event.operation]
            candidates = []
            for match in possible:
                arguments = [left == right for left, right in zip(event.arguments, match.arguments)]
                candidates.append(z3.And(match.guard, event.index == match.index, *arguments))
            same.append(z3.Implies(event.guard, z3.Or(*candidates)))
        return z3.And(*same)

    def render(self, model):
        def argument(value):
            interpreted = model.eval(value, model_completion=True)
            return z3.is_true(interpreted) if z3.is_bool(value) else str(interpreted)

        result = []
        for event in self.events:
            if not z3.is_true(model.eval(event.guard, model_completion=True)):
                continue
            arguments = [argument(value) for value in event.arguments]
            if event.operation == "sim.schedule":
                result.append({"call": event.operation, "arguments": arguments[:2], "value": arguments[2]})
            else:
                result.append({"call": event.operation, "arguments": arguments})
        return result
