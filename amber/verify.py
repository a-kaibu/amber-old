from dataclasses import dataclass, replace

import z3

from .foreign import integer_bounds
from .project import BUILTINS, digest
from .syntax import Problem, semantic


def primitive(operator, args, *, symbolic=False):
    left = args[0]
    if len(args) == 1:
        if operator == "-":
            return -left
        return z3.Not(left) if symbolic else not left
    right = args[1]
    match operator:
        case "+": return left + right
        case "-": return left - right
        case "*": return left * right
        case "<": return left < right
        case "<=": return left <= right
        case ">": return left > right
        case ">=": return left >= right
        case "==": return left == right
        case "!=": return left != right
        case "&&": return z3.And(left, right) if symbolic else left and right
        case "||": return z3.Or(left, right) if symbolic else left or right
    raise AssertionError(operator)


class Domain:
    def __init__(self, project, previous=None):
        self.enums = {**(previous.enums if previous else {}), **project.enums}
        order = dict.fromkeys([*(previous.enum_order if previous else ()), *project.enum_order])
        self.sorts = {}
        self.variants = {}
        layouts = {}
        for kind in order:
            variants = self.enums[kind]
            layouts[kind] = digest({
                "kind": kind,
                "variants": [(tag, [(field, layouts.get(field)) for field in fields]) for tag, fields in variants.items()],
            })
            name = f"{kind}:{layouts[kind]}"
            definition = z3.Datatype(name)
            for tag, fields in variants.items():
                accessors = [(f"{name}:{tag}:{index}", self.sort(field)) for index, field in enumerate(fields)]
                definition.declare(f"{name}:{tag}", *accessors)
            datatype = definition.create()
            self.sorts[kind] = datatype
            for index, (tag, fields) in enumerate(variants.items()):
                self.variants[kind, tag] = (
                    datatype.constructor(index), datatype.recognizer(index),
                    tuple(datatype.accessor(index, field) for field in range(len(fields))),
                )

    def sort(self, kind):
        if kind.startswith("@") and kind not in self.sorts:
            self.sorts[kind] = z3.DeclareSort(kind)
        if kind in self.sorts:
            return self.sorts[kind]
        return z3.BoolSort() if kind == "Bool" else z3.IntSort()


@dataclass(frozen=True)
class Query:
    kind: str
    assertions: tuple
    expected: str
    smt_hash: str
    model: object | None


class Verification:
    def __init__(self, project, domain, *, queries=None, solve=True, cache=None):
        self.project = project
        self.domain = domain
        self.solver = z3.Solver()
        self.solver.set(timeout=3000, random_seed=0)
        self.observations = {}
        self.pure_calls = {}
        self.obligations = []
        self.call_count = 0
        self.queries = queries
        self.solve = solve
        self.cache = cache

    def sort(self, kind):
        return self.domain.sort(kind)

    def input(self, name, kind):
        variable = z3.Const(f"input:{name}", self.sort(kind))
        self.observations[name] = (variable, kind)
        return variable

    def counterexample(self):
        model = self.solver.model()
        return {name: self.model_value(model, value, kind, decimal=True)
                for name, (value, kind) in self.observations.items()}

    def model_value(self, model, value, kind, *, decimal=False):
        actual = model.eval(value, model_completion=True)
        if kind == "Bool":
            return z3.is_true(actual)
        if kind in self.domain.enums:
            for tag, fields in self.domain.enums[kind].items():
                _, recognizes, getters = self.domain.variants[kind, tag]
                if recognizes.ctx is not value.ctx:
                    recognizes = recognizes.translate(value.ctx)
                    getters = tuple(getter.translate(value.ctx) for getter in getters)
                if z3.is_true(model.eval(recognizes(actual), model_completion=True)):
                    if not fields:
                        return tag
                    values = [self.model_value(model, getter(actual), field, decimal=decimal)
                              for getter, field in zip(getters, fields)]
                    return {"tag": tag, "values": values}
            raise AssertionError(f"Unrecognized model value for {kind}")
        return str(actual) if decimal else actual.as_long()

    def check(self, formula, expected, code, message, span, **details):
        self.solver.push()
        self.solver.add(formula)
        kind = code.removeprefix("E_").lower()
        smt_hash = digest([str(expected), self.solver.sexpr()])
        try:
            query = None
            if self.queries is not None or self.cache is not None:
                query = Query(kind, tuple(self.solver.assertions()), str(expected), smt_hash, None)
            cached = self.cache is not None and self.cache.lookup(query)
            if self.solve and not cached:
                if self.cache is not None:
                    self.cache.solver_checks += 1
                outcome = self.solver.check()
                if outcome == z3.unknown:
                    raise Problem("E_UNKNOWN", message, span, obligation=code,
                                  solver_reason=self.solver.reason_unknown(), **details)
                if outcome != expected:
                    counterexample = self.counterexample() if outcome == z3.sat else None
                    raise Problem(code, message, span, counterexample=counterexample, **details)
                if query is not None and expected == z3.sat:
                    query = replace(query, model=self.solver.model())
                if self.cache is not None:
                    self.cache.remember(query)
            if self.queries is not None:
                self.queries.append(query)
        finally:
            self.solver.pop()
        self.obligations.append({"kind": kind, "smt_hash": smt_hash})

    def prove(self, path, formula, code, message, span, **details):
        self.check(z3.And(path, z3.Not(formula)), z3.unsat, code, message, span, **details)

    def constraint(self, kind, value):
        if kind in self.project.refinements:
            return self.expression(self.project.refinements[kind], {"self": value}, z3.BoolVal(True))
        if kind in self.domain.enums:
            guards = []
            for tag, fields in self.domain.enums[kind].items():
                _, recognizes, getters = self.domain.variants[kind, tag]
                if fields:
                    clauses = [self.constraint(field, getter(value)) for field, getter in zip(fields, getters)]
                    guards.append(z3.Implies(recognizes(value), z3.And(*clauses)))
            return z3.And(*guards)
        return z3.BoolVal(True)

    def abi_constraint(self, abi, value, *, input_position):
        if abi == "bool":
            return z3.BoolVal(True)
        minimum, maximum = integer_bounds(abi, input_position=input_position)
        return z3.And(value >= minimum, value <= maximum)

    def expression(self, node, scope, path):
        kind, value, args = node.kind, node.value, node.args
        if kind == "int":
            return z3.IntVal(value)
        if kind == "bool":
            return z3.BoolVal(value)
        if kind == "name":
            return scope[value]
        if kind == "variant":
            constructor, _, _ = self.domain.variants[node.type, value]
            return constructor(*(self.expression(arg, scope, path) for arg in args))
        if kind == "if":
            condition = self.expression(args[0], scope, path)
            yes = self.expression(args[1], scope, z3.And(path, condition))
            no = self.expression(args[2], scope, z3.And(path, z3.Not(condition)))
            return z3.If(condition, yes, no)
        if kind == "match":
            subject = self.expression(args[0], scope, path)
            arms = []
            for tag, names, arm in args[1]:
                _, recognizes, getters = self.domain.variants[args[0].type, tag]
                condition = recognizes(subject)
                arm_scope = {**scope, **{name: getter(subject) for name, getter in zip(names, getters)}}
                arms.append((condition, self.expression(arm, arm_scope, z3.And(path, condition))))
            result = arms.pop()[1]
            for condition, arm in reversed(arms):
                result = z3.If(condition, arm, result)
            return result
        if kind == "parallel":
            results = [self.block(bindings, result, scope, path) for bindings, result in args]
            constructor, _, _ = self.domain.variants[node.type, "Both"]
            return constructor(*results)
        if kind in {"at", "concat"}:
            return self.vector(kind, node, scope, path)
        if kind == "call":
            return self.call(node, [self.expression(arg, scope, path) for arg in args], path)
        left = self.expression(args[0], scope, path)
        if kind == "refine":
            self.prove(path, self.constraint(node.type, left), "E_REFINEMENT",
                       f"Value may violate {node.type}", node.span, type=node.type)
            return left
        if kind == "widen":
            return left
        if kind == "unary":
            return primitive(value, [left], symbolic=True)
        if value == "&&":
            path = z3.And(path, left)
        elif value == "||":
            path = z3.And(path, z3.Not(left))
        right = self.expression(args[1], scope, path)
        return primitive(value, [left, right], symbolic=True)

    def vector(self, kind, node, scope, path):
        left_node, right_node = node.args
        left = self.expression(left_node, scope, path)
        right = self.expression(right_node, scope, path)
        _, _, left_fields = self.domain.variants[left_node.type, "Items"]
        if kind == "at":
            self.prove_index(right, node, path)
            selected = left_fields[-1](left)
            for position in reversed(range(len(left_fields) - 1)):
                selected = z3.If(right == position, left_fields[position](left), selected)
            return selected
        _, _, right_fields = self.domain.variants[right_node.type, "Items"]
        constructor, _, _ = self.domain.variants[node.type, "Items"]
        return constructor(*(field(left) for field in left_fields), *(field(right) for field in right_fields))

    def prove_index(self, index, node, path):
        self.prove(path, z3.And(0 <= index, index < node.value), "E_INDEX",
                   "Vector index may be out of bounds", node.span, length=node.value)

    def call(self, node, args, path):
        name = node.value
        self.call_count += 1
        label = f"call[{self.call_count}] {name}"
        if name in BUILTINS:
            result = z3.Const(label, self.sort(node.type))
            self.observations[label] = (result, node.type)
            return result
        callee = self.project.implementations[name]
        sig = callee.signature
        scope = {param: arg for (param, _), arg in zip(sig.params, args)}
        for clause in callee.requires:
            self.prove(path, self.expression(clause, scope, path), "E_PRECONDITION",
                       f"Call may violate precondition of {name}", node.span, callee=name)
        if sig.effects:
            result = z3.Const(label, self.sort(node.type))
        else:
            if name not in self.pure_calls:
                sorts = [self.sort(kind) for _, kind in sig.params]
                self.pure_calls[name] = z3.Function(f"fn:{name}", *sorts, self.sort(node.type))
            result = self.pure_calls[name](*args)
        self.observations[label] = (result, node.type)
        self.solver.add(z3.Implies(path, self.constraint(node.type, result)))
        if sig.syntax.external:
            abi = self.abi_constraint(sig.syntax.external.output, result, input_position=False)
            self.solver.add(z3.Implies(path, abi))
        for clause in callee.ensures:
            self.solver.add(z3.Implies(path, self.expression(clause, {**scope, "result": result}, path)))
        return result

    def block(self, bindings, result, surrounding, path):
        scope = surrounding.copy()
        for param, expression in bindings:
            scope[param] = self.expression(expression, scope, path)
        return self.expression(result, scope, path)

    def function(self, name):
        impl = self.project.implementations[name]
        sig = impl.signature
        path = z3.BoolVal(True)
        params = {param: self.input(param, kind) for param, kind in sig.params}
        assumptions = self.input_constraints(impl, params)
        self.check(z3.And(*assumptions), z3.sat, "E_VACUOUS",
                   f"Unsatisfiable input contract for {name}", sig.syntax.span)
        self.solver.add(*assumptions)
        if sig.syntax.external:
            self.external(impl, params, path)
            return
        result = self.block(impl.bindings, impl.result, params, path)
        for clause in impl.ensures:
            self.prove(path, self.expression(clause, {**params, "result": result}, path),
                       "E_POSTCONDITION", f"Implementation may violate postcondition of {name}", clause.span)

    def input_constraints(self, implementation, scope):
        path = z3.BoolVal(True)
        return [
            *(self.constraint(kind, scope[param]) for param, kind in implementation.signature.params),
            *(self.expression(clause, scope, path) for clause in implementation.requires),
        ]

    def external(self, impl, params, path):
        signature = impl.signature
        external = signature.syntax.external
        for (name, _), abi in zip(signature.params, external.inputs):
            self.prove(path, self.abi_constraint(abi, params[name], input_position=True),
                       "E_FOREIGN_RANGE", f"Parameter {name} may not fit the Go {abi} ABI",
                       signature.syntax.span, parameter=name, abi=abi)
        result = z3.Const("foreign:result", self.sort(signature.returns))
        scope = {**params, "result": result}
        conditions = [self.constraint(signature.returns, result),
                      self.abi_constraint(external.output, result, input_position=False)]
        conditions.extend(self.expression(clause, scope, path) for clause in impl.ensures)
        self.prove(path, z3.Exists([result], z3.And(*conditions)), "E_FOREIGN_CONTRACT",
                   f"External contract of {signature.name} has no valid result for some input",
                   signature.syntax.span)


def verify(project, *, evidence=None, solve=True, cache=None):
    if not solve and evidence is None:
        raise ValueError("Solver-free regeneration requires an evidence collector")
    if cache is not None and (evidence is not None or not solve):
        raise ValueError("Use the proof cache only for ordinary verification")
    domain = Domain(project)
    context = project.baseline()
    context_hash = digest({"schema": context["schema"], "types": context["types"],
                           "layers": context["modules"], "policy": context["policy"]})
    refinements = {}
    for name, node in sorted(project.refinements.items()):
        queries = evidence.setdefault(f"type:{name}", []) if evidence is not None else None
        verification = Verification(project, domain, queries=queries, solve=solve, cache=cache)
        value = verification.input("self", "Int")
        verification.check(verification.constraint(name, value), z3.sat, "E_EMPTY_TYPE",
                           f"Refinement {name} has no values", node.span)
        refinements[name] = {"obligations": verification.obligations}
    functions = {}
    for name in project.order:
        queries = evidence.setdefault(f"function:{name}", []) if evidence is not None else None
        verification = Verification(project, domain, queries=queries, solve=solve, cache=cache)
        verification.function(name)
        impl = project.implementations[name]
        dependencies = {callee: project.contract(callee) for callee in sorted(impl.calls - BUILTINS.keys())}
        environment = {callee: BUILTINS[callee] for callee in sorted(impl.calls & BUILTINS.keys())}
        assumptions = {}
        if impl.signature.syntax.external:
            assumptions[name] = semantic(impl.signature.syntax.external)
        externs = set(environment) | assumptions.keys()
        for callee in dependencies:
            externs.update(functions[callee]["externs"])
            assumptions.update(functions[callee]["external_assumptions"])
        functions[name] = {
            "subject_hash": digest({
                "context": context_hash, "contract": project.contract(name),
                "ir": {"bindings": semantic(impl.bindings), "result": semantic(impl.result)},
                "callee_contracts": dependencies, "externs": environment,
            }),
            "obligations": verification.obligations,
            "externs": sorted(externs),
            "external_assumptions": assumptions,
        }
    protocols = {}
    for name, model in project.protocols.reports.items():
        obligations = []
        for kind, actions in project.protocols.availability(name):
            queries = evidence.setdefault(f"protocol:{name}:{kind}", []) if evidence is not None else None
            check = Verification(project, domain, queries=queries, solve=solve, cache=cache)
            token = check.input("token", kind)
            check.solver.add(check.constraint(kind, token))
            available = []
            for action in actions:
                impl = project.implementations[action]
                first, *extras = impl.signature.params
                variables = {param: z3.Const(f"protocol:{action}:{param}", check.sort(type_))
                             for param, type_ in extras}
                scope = {first[0]: token, **variables}
                guard = z3.And(*check.input_constraints(impl, scope))
                available.append(z3.Exists(list(variables.values()), guard) if variables else guard)
            check.prove(z3.BoolVal(True), z3.Or(*available), "E_PROTOCOL_DISABLED",
                        f"No declared operation is enabled for a token in {kind}",
                        project.protocols.declarations[name].span, protocol=name, state=kind, actions=actions)
            obligations.extend(check.obligations)
        protocols[name] = {**model, "availability_obligations": obligations}
    return {
        "solver": f"Z3 {z3.get_version_string()}",
        "functions": functions,
        "refinements": refinements,
        "protocols": protocols,
    }
