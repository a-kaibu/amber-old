from dataclasses import dataclass

import z3


class UnsupportedTranslation(ValueError):
    pass


@dataclass(frozen=True)
class Nominal:
    kind: str
    value: object


@dataclass(frozen=True)
class Record:
    tag: str
    fields: tuple


@dataclass(frozen=True)
class Choice:
    guard: object
    yes: object
    no: object


class EnumSemantics:
    def __init__(self, project, domain):
        self.project = project
        self.domain = domain
        self.remaining = 50000

    def step(self):
        self.remaining -= 1
        if self.remaining < 0:
            raise UnsupportedTranslation("enum comparison expansion limit exceeded")

    def from_amber(self, kind, value):
        if kind in self.project.enums:
            return "enumValue", Nominal(kind, value)
        return ("bool" if kind == "Bool" else "*big.Int"), value

    def alternatives(self, value, guard):
        self.step()
        if isinstance(value, Record):
            yield guard, value
        elif isinstance(value, Choice):
            yield from self.alternatives(value.yes, z3.And(guard, value.guard))
            yield from self.alternatives(value.no, z3.And(guard, z3.Not(value.guard)))
        else:
            for tag, fields in self.domain.enums[value.kind].items():
                _, recognizes, accessors = self.domain.variants[value.kind, tag]
                condition = z3.And(guard, recognizes(value.value))
                payload = tuple(self.from_amber(kind, accessor(value.value))
                                for kind, accessor in zip(fields, accessors))
                yield condition, Record(tag, payload)

    def cases(self, value):
        return list(self.alternatives(value, z3.BoolVal(True)))

    def select(self, condition, yes, no):
        kind, left = yes
        _, right = no
        if kind == "enumValue":
            return kind, Choice(condition, left, right)
        return kind, z3.If(condition, left, right)

    def default(self, kind):
        if kind == "enumValue":
            return kind, Record("", ())
        if kind == "bool":
            return kind, z3.BoolVal(False)
        return kind, z3.IntVal(0)

    def test_tag(self, value, tag):
        return z3.Or(*(guard for guard, record in self.cases(value) if record.tag == tag))

    def field(self, value, index, asserted):
        result = self.default(asserted)
        valid = []
        for guard, record in self.cases(value):
            for position, field in enumerate(record.fields):
                if field[0] != asserted or (type(index) is int and index != position):
                    continue
                active = guard if type(index) is int else z3.And(guard, index == position)
                valid.append(active)
                result = self.select(active, field, result)
        return result, z3.Or(*valid)

    def compare(self, left, right):
        """Return structural equality and whether the runtime comparator can finish."""
        self.step()
        kind, a = left
        other, b = right
        if kind != other:
            return z3.BoolVal(False), z3.BoolVal(False)
        if kind in {"bool", "*big.Int"}:
            return a == b, z3.BoolVal(True)
        if kind != "enumValue":
            return z3.BoolVal(False), z3.BoolVal(False)
        equal = []
        safe = []
        for a_guard, a_record in self.cases(a):
            for b_guard, b_record in self.cases(b):
                if a_record.tag != b_record.tag or len(a_record.fields) != len(b_record.fields):
                    continue
                guard = z3.And(a_guard, b_guard)
                for a_item, b_item in zip(a_record.fields, b_record.fields):
                    item_equal, item_safe = self.compare(a_item, b_item)
                    safe.append(z3.Implies(guard, item_safe))
                    guard = z3.And(guard, item_equal)
                equal.append(guard)
        return z3.Or(*equal), z3.And(*safe)

    def render(self, model, item):
        kind, value = item
        if kind == "bool":
            return z3.is_true(model.eval(value, model_completion=True))
        if kind != "enumValue":
            return str(model.eval(value, model_completion=True))
        for guard, record in self.cases(value):
            if z3.is_true(model.eval(guard, model_completion=True)):
                if not record.fields:
                    return record.tag
                return {"tag": record.tag, "values": [self.render(model, field) for field in record.fields]}
        raise AssertionError("no selected variant in the Go model")
