from hashlib import sha256
import json
from pathlib import Path
import re
import shutil
import subprocess

import z3

from .foreign import integer_bounds
from .go import Emitter, function_name, go_type
from .project import BUILTINS
from .syntax import Problem
from .translation_effects import EffectOracle, EffectTrace
from .translation_enums import EnumSemantics, Record, UnsupportedTranslation
from .translation_schedule import explore
from .verify import Domain, Verification, primitive, verify


def require(condition, message):
    if not condition:
        raise UnsupportedTranslation(message)


def go_trees(reference, source, names, opaque):
    compiler = shutil.which("go")
    if compiler is None:
        raise Problem("E_GO_TRANSLATION", "Go is required to parse the generated program")
    helper = Path(__file__).with_name("goast.go")
    payload = json.dumps({"Reference": reference, "Candidate": source, "Names": names, "Opaque": opaque})
    try:
        parsed = subprocess.run(
            [compiler, "run", str(helper)], input=payload, capture_output=True,
            encoding="utf-8", errors="replace", timeout=60, check=False,
        )
    except subprocess.TimeoutExpired as error:
        raise Problem("E_GO_TRANSLATION", "Go parser helper timed out") from error
    if parsed.returncode:
        raise Problem("E_GO_TRANSLATION", "Could not parse the Go translation",
                      parser_error=parsed.stderr.strip()[:4000])
    return json.loads(parsed.stdout)


def eligibility(project):
    supported = set()
    skipped = {}
    opaque = {name for name, sig in project.functions.items() if sig.syntax.external}
    for name in project.order:
        impl = project.implementations[name]
        sig = impl.signature
        if not sig.executable:
            continue
        if sig.syntax.external:
            continue
        if not impl.calls <= supported | opaque | BUILTINS.keys():
            skipped[name] = "depends on a function outside the supported fragment"
            continue
        supported.add(name)
    return supported, skipped, opaque


class SourceSemantics(Verification):
    def __init__(self, project, domain, trace):
        super().__init__(project, domain)
        self.remaining = 20000
        self.actual = None
        self.trace = trace
        self.target_trace = None

    def counterexample(self):
        result = super().counterexample()
        if self.actual is not None:
            enums, item = self.actual
            renderer = EnumSemantics(enums.project, enums.domain)
            result["$go_result"] = renderer.render(self.solver.model(), item)
        if self.target_trace is not None:
            model = self.solver.model()
            result["$amber_trace"] = self.trace.render(model)
            result["$go_trace"] = self.target_trace.render(model)
        return result

    def expression(self, node, scope, path):
        self.remaining -= 1
        require(self.remaining >= 0, "source expansion limit exceeded")
        if node.kind == "refine":
            return self.expression(node.args[0], scope, path)
        if node.kind == "parallel":
            return self.parallel(node, scope, path)
        return super().expression(node, scope, path)

    def prove_index(self, index, node, path):
        # The Amber-side safety obligation has already been checked.
        return None

    def parallel(self, node, scope, path):
        def step(lane, index, state, active):
            bindings, result = node.args[lane]
            local, _ = state
            if index == len(bindings):
                return local, self.expression(result, local, active)
            name, value = bindings[index]
            return {**local, name: self.expression(value, local, active)}, None

        constructor, _, _ = self.domain.variants[node.type, "Both"]

        def join(states):
            return constructor(*(value for _, value in states))

        lengths = [len(bindings) + 1 for bindings, _ in node.args]
        return explore(self.trace, lengths, [(scope, None), (scope, None)], path, step, join, z3.If)

    def call(self, node, args, path):
        if node.value in self.trace.oracle.operations:
            return self.trace.call(node.value, args, path)
        impl = self.project.implementations[node.value]
        scope = {name: value for (name, _), value in zip(impl.signature.params, args)}
        return self.block(impl.bindings, impl.result, scope, path)


class GoSemantics:
    def __init__(self, routines, signatures, enums, trace):
        self.routines = routines
        self.signatures = signatures
        self.active = set()
        self.remaining = 20000
        self.enums = enums
        self.safety = []
        self.trace = trace
        self.operations = {
            (name.replace(".", "_") if name in BUILTINS else function_name(name)): name
            for name in self.trace.oracle.operations
        } if trace is not None else {}

    def invoke(self, name, arguments, path):
        require(name in self.signatures and name in self.routines, f"unsupported callee {name}")
        require(name not in self.active, "recursive target function")
        inputs, output = self.signatures[name]
        self.active.add(name)
        try:
            return self.function(self.routines[name], arguments, inputs, output, path)
        finally:
            self.active.remove(name)

    def function(self, routine, arguments, inputs, output, path):
        fields = routine["inputs"]
        require(isinstance(fields, list) and routine["body"] is not None, "unsupported function declaration")
        require([field["type"] for field in fields] == inputs and routine["output"] == output,
                "Go signature differs from Amber")
        names = [field["name"] for field in fields]
        require("_" not in names and len(set(names)) == len(names), "unsupported parameter declarations")
        require(len(arguments) == len(inputs) and all(kind == arg[0] for kind, arg in zip(inputs, arguments)),
                "Go call argument types differ from its signature")
        return self.block(routine["body"], dict(zip(names, arguments)), output, path)

    def block(self, statements, scope, output, path):
        scope = scope.copy()
        for index, (kind, *args) in enumerate(statements):
            if kind == ":=":
                name, value = args
                require(name != "_", "unsupported blank local")
                scope[name] = self.expression(value, scope, path)
                continue
            if kind == "=":
                require(args[0] == "_" and args[1][0] == "name" and args[1][1] in scope,
                        "unsupported assignment or discarded expression")
                continue
            if kind == "if":
                kind_, condition = self.expression(args[0], scope, path)
                require(kind_ == "bool", "Go if condition is not Bool")
                yes = self.block(args[1], scope, output, z3.And(path, condition))
                no = self.block(statements[index + 1:], scope, output, z3.And(path, z3.Not(condition)))
                return self.enums.select(condition, yes, no)
            if kind == "switch":
                return self.switch(args[0], args[1], statements[index + 1:], scope, output, path)
            if kind == "expression" and args[0] == [
                "call", ["name", "panic"], ["string", "invalid enum value"],
            ]:
                require("panic" not in scope and index == len(statements) - 1, "unsupported Go panic")
                self.safety.append(z3.Not(path))
                return self.enums.default(output)
            if kind == "return":
                require(index == len(statements) - 1, "statements after Go return")
                value = self.expression(args[0], scope, path)
                require(value[0] == output, "Go return type differs from the signature")
                return value
            raise UnsupportedTranslation("unsupported Go statement")
        raise UnsupportedTranslation("Go block may fall through")

    def switch(self, member, cases, tail, scope, output, path):
        require(member[0] == "member" and member[2] == "tag", "unsupported Go switch")
        kind, subject = self.expression(member[1], scope, path)
        require(kind == "enumValue", "Go switch subject is not an enum")
        arms = []
        for tag, body in cases:
            require(tag[0] == "string", "Go enum case must have a literal tag")
            condition = self.enums.test_tag(subject, tag[1])
            value = self.block(body, scope, output, z3.And(path, condition))
            arms.append((condition, value))
            path = z3.And(path, z3.Not(condition))
        result = self.block(tail, scope, output, path)
        for condition, value in reversed(arms):
            result = self.enums.select(condition, value, result)
        return result

    def expression(self, expression, scope, path):
        self.remaining -= 1
        require(self.remaining >= 0, "target expansion limit exceeded")
        kind, *args = expression
        if kind == "name":
            if args[0] in scope:
                return scope[args[0]]
            require(args[0] in {"true", "false"}, f"unresolved Go identifier {args[0]}")
            return "bool", z3.BoolVal(args[0] == "true")
        if kind == "constant":
            require(re.fullmatch(r"0|[1-9][0-9]{0,9}", args[0]) and int(args[0]) < 2**31,
                    "unsupported Go machine integer literal")
            return "machine", z3.IntVal(args[0])
        if kind == "unary":
            op, expression = args
            type_, value = self.expression(expression, scope, path)
            require(op == "!" and type_ == "bool", "unsupported Go unary operation")
            return "bool", z3.Not(value)
        if kind == "binary":
            op, left, right = args
            a_kind, a = self.expression(left, scope, path)
            require(op not in {"&&", "||"} or a_kind == "bool", "unsupported Go short-circuit operand")
            if op == "&&":
                path = z3.And(path, a)
            elif op == "||":
                path = z3.And(path, z3.Not(a))
            b_kind, b = self.expression(right, scope, path)
            allowed = {"bool": {"&&", "||", "==", "!="}, "machine": {"==", "!=", "<", "<=", ">", ">="}}
            require(a_kind == b_kind and op in allowed.get(a_kind, ()), "unsupported Go binary operation")
            return "bool", primitive(op, [a, b], symbolic=True)
        if kind == "call":
            return self.call(args[0], args[1:], scope, path)
        if kind == "enum":
            tag, items = args
            require(tag[0] == "string", "Go enum literal must have a literal tag")
            return "enumValue", Record(tag[1], tuple(self.expression(item, scope, path) for item in items))
        if kind == "parallel":
            return self.parallel(*args, scope, path)
        if kind == "assert":
            index, asserted = args
            require(index[0] == "index" and asserted in {"bool", "*big.Int", "enumValue"},
                    "unsupported Go type assertion")
            member, position = index[1:]
            require(member[0] == "member" and member[2] == "values", "unsupported Go payload selector")
            kind_, value = self.expression(member[1], scope, path)
            require(kind_ == "enumValue", "Go payload subject is not an enum")
            if position[0] == "constant" and re.fullmatch(r"0|[1-9][0-9]{0,8}", position[1]):
                offset = int(position[1])
            else:
                type_, offset = self.expression(position, scope, path)
                require(type_ == "machine", "unsupported Go index type")
            field, safe = self.enums.field(value, offset, asserted)
            self.safety.append(z3.Implies(path, safe))
            return field
        raise UnsupportedTranslation("unsupported Go expression")

    def parallel(self, receiver, tag, lanes, scope, path):
        surrounding = {name: value for name, value in scope.items() if name != "output"}
        require(self.expression(receiver, surrounding, path)[0] == "*simulation"
                and tag[0] == "string", "unsupported Go scheduler invocation")
        slots = []
        scopes = []
        for locals_, assignments in lanes:
            names = [name for name, _ in assignments[:-1]]
            require(set(locals_) == set(names) and len(set(names)) == len(names)
                    and not {"_", "output"}.intersection(names),
                    "Go scheduler locals must be assigned once")
            slots.append(assignments[-1][0])
            scopes.append(({name: value for name, value in surrounding.items() if name not in locals_}, None))
        require(set(slots) == {"output[0]", "output[1]"}, "Go scheduler join requires one value for each slot")

        def step(lane, index, state, active):
            local, _ = state
            assignments = lanes[lane][1]
            name, expression = assignments[index]
            value = self.expression(expression, local, active)
            if index == len(assignments) - 1:
                return local, value
            return {**local, name: value}, None

        def join(states):
            fields = [states[slots.index(slot)][1] for slot in ("output[0]", "output[1]")]
            return "enumValue", Record(tag[1], tuple(fields))

        lengths = [len(assignments) for _, assignments in lanes]
        return explore(self.trace, lengths, scopes, path, step, join, self.enums.select)

    def call(self, target, raw_args, scope, path):
        kind, *parts = target
        if kind == "name":
            name = parts[0]
            require(name not in scope, "unsupported shadowed Go callee")
            if name == "integer":
                require(len(raw_args) == 1 and raw_args[0][0] == "string"
                        and re.fullmatch(r"-?[0-9]{1,1000}", raw_args[0][1]), "unsupported bigint literal")
                return "*big.Int", z3.IntVal(raw_args[0][1])
            arguments = [self.expression(arg, scope, path) for arg in raw_args]
            if name in self.operations:
                operation = self.operations[name]
                _, parameters, result = self.trace.oracle.operations[operation]
                expected = ["*simulation", *(go_type(kind, self.enums.project) for _, kind in parameters)]
                require([kind for kind, _ in arguments] == expected,
                        "wrong Go runtime call signature")
                response = self.trace.call(operation, [value for _, value in arguments[1:]], path)
                return self.enums.from_amber(result, response)
            if name == "equalValue":
                require(len(arguments) == 2, "unsupported Go equality call")
                result, safe = self.enums.compare(*arguments)
                self.safety.append(z3.Implies(path, safe))
                return "bool", result
            return self.invoke(name, arguments, path)
        if kind == "function":
            routine = parts[0]
            require(not raw_args and routine["output"] in {"bool", "*big.Int", "enumValue"}
                    and routine["inputs"] == [] and routine["body"] is not None,
                    "unsupported Go function literal")
            return self.block(routine["body"], scope, routine["output"], path)
        if kind == "member":
            receiver, method = parts
            if method == "Int64":
                type_, left = self.expression(receiver, scope, path)
                require(type_ == "*big.Int" and not raw_args, "invalid Go index conversion")
                low, high = integer_bounds("int64", input_position=True)
                self.safety.append(z3.Implies(path, z3.And(low <= left, left <= high)))
                return "machine", left
            if method == "Cmp":
                type_, left = self.expression(receiver, scope, path)
                require(type_ == "*big.Int", "invalid bigint comparison")
            arguments = [self.expression(arg, scope, path) for arg in raw_args]
            require(all(type_ == "*big.Int" for type_, _ in arguments), "wrong Go bigint argument")
            values = [value for _, value in arguments]
            if method == "Cmp":
                require(len(values) == 1, "invalid bigint comparison")
                right = values[0]
                return "machine", z3.If(left < right, -1, z3.If(left > right, 1, 0))
            require(receiver == ["call", ["name", "new"], ["member", ["name", "big"], "Int"]]
                    and "big" not in scope and "new" not in scope, "bigint receiver must be freshly allocated")
            methods = {"Add": ("+", 2), "Sub": ("-", 2), "Mul": ("*", 2), "Neg": ("-", 1)}
            require(method in methods and len(values) == methods[method][1], "unsupported bigint mutation")
            return "*big.Int", primitive(methods[method][0], values, symbolic=True)
        raise UnsupportedTranslation("unsupported Go call target")


class GoForeign(GoSemantics):
    def __init__(self, check, enums, implementation, alias):
        super().__init__({}, {}, enums, None)
        self.check = check
        self.implementation = implementation
        self.signature = implementation.signature
        self.boundary = self.signature.syntax.external
        self.alias = alias
        self.reserved = {"_", "bool", "int", "int64", "uint64", "big", "new", "integer",
                         "fail", "simulation", "true", "false", self.alias}
        self.host = None
        self.record = None
        self.host_value = check.input("$host_result", self.signature.returns)
        check.solver.add(check.abi_constraint(self.boundary.output, self.host_value, input_position=False))

    def verify(self, routine, inputs):
        parameters = routine["inputs"]
        kinds = ["*simulation", *(go_type(kind, self.enums.project) for _, kind in self.signature.params)]
        require(isinstance(parameters, list) and [field["type"] for field in parameters] == kinds
                and routine["output"] == go_type(self.signature.returns, self.enums.project)
                and routine["body"] is not None, "foreign wrapper signature differs from Amber")
        names = [field["name"] for field in parameters]
        require(not self.reserved.intersection(names) and len(set(names)) == len(names),
                "invalid foreign wrapper parameters")
        values = [inputs[name] for name, _ in self.signature.params]
        scope = {name: pair for name, pair in zip(names, zip(kinds, [None, *values]))}
        live, result = self.run(routine["body"], scope, z3.BoolVal(True), returns=True)
        require(self.host is not None and self.record is not None, "missing host call or foreign trace event")
        host_path, supplied = self.host
        record_path, recorded = self.record
        require(result[0] == routine["output"], "wrong Amber bridge return type")
        path = z3.BoolVal(True)
        expected = path
        if self.boundary.mode == "checked":
            returned = {**inputs, "result": self.host_value}
            expected = z3.And(
                self.check.constraint(self.signature.returns, self.host_value),
                *(self.check.expression(clause, returned, path) for clause in self.implementation.ensures),
            )
        return z3.And(
            *self.safety, host_path, *(given == original for given, original in zip(supplied, values)),
            live == expected, record_path == expected,
            z3.Implies(live, result[1] == self.host_value),
            z3.Implies(live, z3.And(*(given == original for given, original in zip(recorded, [self.host_value, *values])))),
        )

    def run(self, statements, scope, path, *, returns=False):
        scope = scope.copy()
        for index, (kind, *args) in enumerate(statements):
            if kind == "var":
                name, signature, binding = args
                expected = f"func({', '.join(self.boundary.inputs)}) {self.boundary.output}"
                require(name not in scope and name not in self.reserved and signature == expected
                        and binding == ["member", ["name", self.alias], self.boundary.symbol],
                        "foreign symbol or ABI signature differs from declaration")
                scope[name] = "host", None
            elif kind == ":=":
                name, value = args
                require(name not in scope and name not in self.reserved, "unsupported foreign local")
                scope[name] = self.expression(value, scope, path)
            elif kind == "=":
                require(args[0] == "_" and args[1][0] == "name" and args[1][1] in scope,
                        "unsupported foreign assignment")
            elif kind == "scope":
                path, _ = self.run(args[0], scope, path)
            elif kind == "if":
                type_, condition = self.expression(args[0], scope, path)
                fail = args[1][0][1] if len(args[1]) == 1 and args[1][0][0] == "expression" else []
                require(type_ == "bool" and "fail" not in scope and len(fail) == 3
                        and fail[:2] == ["call", ["name", "fail"]] and fail[2][0] == "string",
                        "unsupported foreign guard")
                path = z3.And(path, z3.Not(condition))
            elif kind == "expression":
                self.record_event(args[0], scope, path)
            elif kind == "return":
                require(returns and index == len(statements) - 1, "misplaced foreign return")
                return path, self.expression(args[0], scope, path)
            else:
                raise UnsupportedTranslation("unsupported foreign wrapper statement")
        require(not returns, "missing foreign wrapper return")
        return path, None

    def record_event(self, expression, scope, path):
        require(len(expression) >= 3 and expression[0] == "call"
                and expression[1][0] == "member" and expression[1][2] == "record"
                and expression[2] == ["string", self.signature.name]
                and self.host is not None and self.record is None, "invalid foreign trace event")
        receiver = self.expression(expression[1][1], scope, path)
        values = [self.expression(arg, scope, path) for arg in expression[3:]]
        kinds = [go_type(kind, self.enums.project) for kind in
                 (self.signature.returns, *(kind for _, kind in self.signature.params))]
        require(receiver[0] == "*simulation" and [kind for kind, _ in values] == kinds,
                "foreign trace payload types differ from declaration")
        self.record = path, [value for _, value in values]

    def call(self, target, raw_args, scope, path):
        if target[0] == "name":
            name = target[1]
            if name in scope and scope[name][0] == "host":
                arguments = [self.expression(arg, scope, path) for arg in raw_args]
                require(self.host is None and [kind for kind, _ in arguments] == list(self.boundary.inputs),
                        "wrong foreign call count or ABI argument types")
                self.host = path, [value for _, value in arguments]
                return self.boundary.output, self.host_value
            if name in {"int", "int64", "uint64"}:
                require(name not in scope and len(raw_args) == 1, "unsupported Go integer conversion")
                kind, value = self.expression(raw_args[0], scope, path)
                require(kind in {"int", "int64", "uint64"}, "invalid Go integer conversion")
                self.require_range(name, value, path)
                return name, value
        if target[0] == "member":
            receiver, method = target[1:]
            if method in {"Int64", "Uint64"}:
                kind, value = self.expression(receiver, scope, path)
                require(kind == "*big.Int" and not raw_args, "invalid bigint conversion")
                abi = method.lower()
                self.require_range(abi, value, path)
                return abi, value
            if method in {"NewInt", "SetUint64"}:
                constructors = {
                    "NewInt": (["name", "big"], "int64"),
                    "SetUint64": (["call", ["name", "new"], ["member", ["name", "big"], "Int"]], "uint64"),
                }
                expected, abi = constructors[method]
                require(receiver == expected and "big" not in scope and "new" not in scope
                        and len(raw_args) == 1, "wrong Go bigint constructor")
                kind, result = self.expression(raw_args[0], scope, path)
                require(kind == abi, "wrong constructor ABI input")
                return "*big.Int", result
        return super().call(target, raw_args, scope, path)

    def require_range(self, abi, value, path):
        least, most = integer_bounds(abi, input_position=True)
        self.safety.append(z3.Implies(path, z3.And(least <= value, value <= most)))


def validate_go(project, source, *, strict=False, verification=None):
    if verification is None:
        verification = verify(project)
    supported, unproved, opaque = eligibility(project)
    names = {name: function_name(name) for name in sorted(supported)}
    emitter = Emitter(project)
    reference, candidate = go_trees(emitter.source(), source, list(names.values()),
                                    [function_name(name) for name in sorted(opaque)])
    if reference["scaffold"] != candidate["scaffold"]:
        raise Problem("E_GO_SCAFFOLD", "Go imports, runtime, or unsupported declarations differ from the backend scaffold")
    if candidate["routines"].keys() != reference["routines"].keys():
        raise Problem("E_GO_TRANSLATION", "A Go function required by the translation is missing")
    if candidate["foreign"].keys() != reference["foreign"].keys():
        raise Problem("E_GO_FOREIGN", "A Go wrapper required by the translation is missing")
    signatures = {}
    for name, go_name in names.items():
        sig = project.functions[name]
        inputs = ["*simulation", *(go_type(kind, project) for _, kind in sig.params)]
        signatures[go_name] = inputs, go_type(sig.returns, project)
    verified = []
    proofs = {}
    domain = Domain(project)
    for name in sorted(supported):
        enums = EnumSemantics(project, domain)
        oracle = EffectOracle(project, domain)
        before, after = EffectTrace(oracle), EffectTrace(oracle)
        implementation = project.implementations[name]
        signature = implementation.signature
        check = SourceSemantics(project, domain, before)
        scope = {param: check.input(param, kind) for param, kind in signature.params}
        check.solver.add(*check.input_constraints(implementation, scope))
        try:
            expected = check.block(implementation.bindings, implementation.result, scope, z3.BoolVal(True))
            arguments = [("*simulation", None), *(enums.from_amber(kind, scope[param]) for param, kind in signature.params)]
            target = GoSemantics(candidate["routines"], signatures, enums, after)
            actual = target.invoke(names[name], arguments, z3.BoolVal(True))
            equivalent, _ = enums.compare(enums.from_amber(signature.returns, expected), actual)
        except UnsupportedTranslation as error:
            unproved[name] = str(error)
            continue
        check.observations["$amber_result"] = expected, signature.returns
        safety_hash = None
        if target.safety:
            check.prove(z3.BoolVal(True), z3.And(*target.safety), "E_GO_RUNTIME",
                        f"Go translation may panic in {name}", signature.syntax.span, function=name)
            safety_hash = check.obligations[-1]["smt_hash"]
        trace_hash = None
        if before.events or after.events:
            check.target_trace = after
            check.prove(z3.BoolVal(True), before.equivalent(after), "E_GO_EFFECTS",
                        f"Go translation changes the effect trace of {name}", signature.syntax.span, function=name)
            trace_hash = check.obligations[-1]["smt_hash"]
        check.actual = enums, actual
        check.prove(z3.BoolVal(True), equivalent, "E_GO_MISMATCH",
                    f"Go translation changes the result of {name}", signature.syntax.span, function=name)
        verified.append(name)
        proofs[name] = {
            "amber_subject_hash": verification["functions"][name]["subject_hash"],
            "smt_hash": check.obligations[-1]["smt_hash"],
        }
        if safety_hash:
            proofs[name]["safety_smt_hash"] = safety_hash
        if trace_hash:
            proofs[name]["effect_smt_hash"] = trace_hash
    for name in sorted(opaque):
        implementation = project.implementations[name]
        signature = implementation.signature
        go_name = function_name(name)
        routine = candidate["foreign"][go_name]
        check = Verification(project, domain)
        scope = {param: check.input(param, kind) for param, kind in signature.params}
        check.solver.add(*check.input_constraints(implementation, scope))
        try:
            alias = emitter.imports[signature.syntax.external.package]
            boundary = GoForeign(check, EnumSemantics(project, domain), implementation, alias)
            valid = boundary.verify(routine, scope)
        except UnsupportedTranslation as error:
            if routine != reference["foreign"][go_name]:
                raise Problem("E_GO_FOREIGN", str(error), signature.syntax.span, function=name) from error
            unproved[name] = str(error)
            continue
        check.prove(z3.BoolVal(True), valid, "E_GO_FOREIGN",
                    f"Go wrapper changes arguments, guards, trace, or return value of {name}",
                    signature.syntax.span, function=name)
        verified.append(name)
        proofs[name] = {
            "amber_subject_hash": verification["functions"][name]["subject_hash"],
            "smt_hash": check.obligations[-1]["smt_hash"],
            "external_boundary": signature.syntax.external.mode,
        }
    verified.sort()
    if strict and unproved:
        raise Problem("E_GO_UNCHECKED", f"{len(unproved)} functions lack translation validation",
                      validated=verified, unproved=unproved)
    return {
        "validated": verified,
        "unproved": unproved,
        "go_sha256": sha256(source.encode("utf-8")).hexdigest(),
        "proofs": proofs,
    }
