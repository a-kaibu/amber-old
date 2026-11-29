from .foreign import valid_abi_value
from .distributed import Nodes
from .faults import normalize_faults
from .project import BUILTINS
from .syntax import Problem
from .verify import primitive


def step_random(state):
    return (1664525 * state + 1013904223) % 2**32


class Simulation:
    def __init__(self, project, seed, foreign_events=None, *, fail_writes=None, faults=None):
        if type(seed) is not int or not 0 <= seed < 2**32:
            raise Problem("E_INPUT", "Seed must be an unsigned 32-bit integer")
        self.project = project
        self.seed = seed
        self.foreign_events = foreign_events if foreign_events is not None else []
        if faults is not None and fail_writes is not None:
            raise Problem("E_FAULT_PLAN", "Specify one fault plan")
        self.faults = normalize_faults(
            faults if faults is not None else {"write": fail_writes if fail_writes is not None else []}
        )
        self.fail_writes = set(self.faults.get("write", ()))

    def entry(self, name, args):
        signature = self.project.functions.get(name)
        if signature is None or not signature.executable:
            raise Problem("E_INPUT", f"Unknown entry function {name}")
        if not self.project.entrypoint(signature):
            raise Problem("E_LINEAR_BOUNDARY", f"External execution cannot transfer linear values for {name}")
        if not isinstance(args, list) or len(args) != len(signature.params):
            raise Problem("E_INPUT", f"{name} expects {len(signature.params)} arguments in a JSON array")
        for (param, kind), value in zip(signature.params, args):
            if not self.valid_input(kind, value):
                raise Problem("E_INPUT", f"Invalid argument {param} for {kind}", parameter=param, type=kind)
        impl = self.project.implementations[name]
        scope = {param: value for (param, _), value in zip(signature.params, args)}
        if not all(self.expression(clause, scope) for clause in impl.requires):
            raise Problem("E_INPUT", f"Input violates precondition of {name}")
        self.state = self.seed
        self.schedule = self.seed ^ 0x9E3779B9
        self.group_count = 0
        self.time = 1700000000
        self.storage = {}
        self.writes = 0
        self.trace = []
        self.nodes = Nodes(self.faults, self.trace)
        self.foreign_index = 0
        result = self.call(name, args)
        if self.foreign_index != len(self.foreign_events):
            raise Problem("E_FOREIGN_REPLAY", "Replay contains unused Go call events", index=self.foreign_index)
        output = {"result": result, "seed": self.seed, "trace": self.trace}
        if self.faults:
            output["faults"] = self.faults
        return output

    def valid_input(self, kind, value):
        if self.project.integer(kind):
            if type(value) is not int:
                return False
            predicate = self.project.refinements.get(kind)
            return predicate is None or self.expression(predicate, {"self": value})
        if kind == "Bool":
            return type(value) is bool
        variants = self.project.enums[kind]
        if isinstance(value, str):
            return variants.get(value) == ()
        if not isinstance(value, dict) or value.keys() != {"tag", "values"}:
            return False
        tag, values = value["tag"], value["values"]
        if not isinstance(tag, str) or not isinstance(values, list):
            return False
        fields = variants.get(tag)
        return (
            bool(fields) and len(fields) == len(values)
            and all(self.valid_input(field, item) for field, item in zip(fields, values))
        )

    def call(self, name, args):
        if name in BUILTINS:
            return self.builtin(name, args)
        impl = self.project.implementations[name]
        scope = {param: value for (param, _), value in zip(impl.signature.params, args)}
        if impl.signature.syntax.external:
            return self.external(impl, args, scope)
        for name, node in impl.bindings:
            scope[name] = self.expression(node, scope)
        return self.expression(impl.result, scope)

    def builtin(self, name, args):
        match name:
            case "sim.now":
                result = self.time
                self.time += 1
            case "sim.roll":
                self.state = step_random(self.state)
                result = self.state % 100
            case "sim.load":
                result = self.storage.get(args[0], 0)
            case "sim.save":
                self.writes += 1
                result = self.writes not in self.fail_writes
                if result:
                    self.storage[args[0]] = args[1]
            case _:
                result = self.nodes.perform(name, args)
        event = {"call": name, "value": result}
        if args:
            event["arguments"] = args
        self.trace.append(event)
        return result

    def branch(self, bindings, result, surrounding):
        scope = surrounding.copy()
        for name, expression in bindings:
            scope[name] = self.expression(expression, scope)
            yield
        return self.expression(result, scope)

    def parallel(self, blocks, scope):
        group = self.group_count
        self.group_count += 1
        branches = [self.branch(*block, scope) for block in blocks]
        ready = [0, 1]
        steps = [0, 0]
        results = [None, None]
        while ready:
            self.schedule = step_random(self.schedule)
            lane = ready[(self.schedule >> 16) % len(ready)]
            self.trace.append({"call": "sim.schedule", "arguments": [group, steps[lane]], "value": lane})
            steps[lane] += 1
            try:
                next(branches[lane])
            except StopIteration as finished:
                results[lane] = finished.value
                ready.remove(lane)
        return {"tag": "Both", "values": results}

    def external(self, impl, args, scope):
        sig = impl.signature
        external = sig.syntax.external
        index = self.foreign_index
        if index >= len(self.foreign_events):
            raise Problem("E_FOREIGN_REPLAY", f"No replay event for Go call {sig.name}", index=index)
        record = self.foreign_events[index]
        if (not isinstance(record, dict) or record.keys() != {"call", "arguments", "value"}
                or record["call"] != sig.name or not isinstance(record["arguments"], list)
                or record["arguments"] != args
                or not all(valid_abi_value(abi, value, input_position=True)
                           for abi, value in zip(external.inputs, record["arguments"]))):
            raise Problem("E_FOREIGN_REPLAY", f"Replay event does not match Go call {sig.name}", index=index)
        result = record["value"]
        if not valid_abi_value(external.output, result, input_position=False):
            raise Problem("E_FOREIGN_ABI", f"Invalid {external.output} result for {sig.name}", index=index)
        if external.mode == "checked":
            if not self.valid_input(sig.returns, result):
                raise Problem("E_FOREIGN_REFINEMENT", f"External result may violate {sig.returns}", index=index)
            for clause in impl.ensures:
                if not self.expression(clause, {**scope, "result": result}):
                    raise Problem("E_FOREIGN_POSTCONDITION", f"External result violates contract of {sig.name}",
                                  clause.span, index=index)
        self.foreign_index += 1
        self.trace.append({"call": sig.name, "arguments": list(args), "value": result})
        return result

    def expression(self, node, scope):
        kind, value, args = node.kind, node.value, node.args
        if kind in {"int", "bool"} or (kind == "variant" and not args):
            return value
        if kind == "variant":
            return {"tag": value, "values": [self.expression(arg, scope) for arg in args]}
        if kind == "name":
            return scope[value]
        if kind == "if":
            branch = args[1] if self.expression(args[0], scope) else args[2]
            return self.expression(branch, scope)
        if kind == "match":
            subject = self.expression(args[0], scope)
            tag, values = (subject, ()) if isinstance(subject, str) else (subject["tag"], subject["values"])
            for arm_tag, names, arm in args[1]:
                if arm_tag == tag:
                    return self.expression(arm, {**scope, **dict(zip(names, values))})
            raise AssertionError(f"Invalid enum tag {tag}")
        if kind == "call":
            return self.call(value, [self.expression(arg, scope) for arg in args])
        if kind == "parallel":
            return self.parallel(args, scope)
        if kind in {"at", "concat"}:
            left = self.expression(args[0], scope)
            right = self.expression(args[1], scope)
            if kind == "at":
                return left["values"][right]
            fields = (left["values"] if isinstance(left, dict) else []) + (
                right["values"] if isinstance(right, dict) else []
            )
            return {"tag": "Items", "values": fields} if fields else "Items"
        left = self.expression(args[0], scope)
        if kind in {"refine", "widen"}:
            return left
        if kind == "unary":
            return primitive(value, [left])
        if value == "&&":
            return left and self.expression(args[1], scope)
        if value == "||":
            return left or self.expression(args[1], scope)
        return primitive(value, [left, self.expression(args[1], scope)])
