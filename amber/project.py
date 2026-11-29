from dataclasses import dataclass
from hashlib import sha256
import json
from pathlib import Path

from .foreign import GO_ABI, IMPORT_PATH
from .faults import scenario_faults
from .ownership import Ownership
from .protocols import Protocols
from .syntax import Expr, Parser, Problem, TypeRef, semantic


BUILTINS = {
    "sim.now": ("Clock", (), "Int"),
    "sim.roll": ("Random", (), "Int"),
    "sim.load": ("Storage", (("key", "Int"),), "Int"),
    "sim.save": ("Storage", (("key", "Int"), ("value", "Int")), "Bool"),
    "sim.send": ("Network", (("from", "Int"), ("to", "Int"), ("value", "Int")), "Bool"),
    "sim.receive": ("Network", (("node", "Int"),), "Option<Int>"),
    "sim.alive": ("Process", (("node", "Int"),), "Bool"),
    "sim.get_local": ("Process", (("node", "Int"), ("key", "Int")), "Option<Int>"),
    "sim.put_local": ("Process", (("node", "Int"), ("key", "Int"), ("value", "Int")), "Bool"),
}
PRIMITIVES = {"Int", "Bool"}
INDEXED_TYPES = {"Index", "Vector"}
MAX_VECTOR_LENGTH = 256
STANDARD_ENUMS = {
    "Option": (("T",), (("None", ()), ("Some", (TypeRef("T"),)))),
    "Result": (("T", "E"), (("Ok", (TypeRef("T"),)), ("Err", (TypeRef("E"),)))),
    "Pair": (("L", "R"), (("Both", (TypeRef("L"), TypeRef("R"))),)),
}


def constant_bound(expression):
    if expression.kind == "int":
        return expression.value
    if expression.kind == "unary":
        return -constant_bound(expression.args[0])
    if expression.kind == "binary":
        left, right = map(constant_bound, expression.args)
        match expression.value:
            case "+": return left + right
            case "-": return left - right
            case "*": return left * right
    raise Problem("E_VECTOR_LENGTH", "Vector length must be a closed integer expression", expression.span)


def vector_length(reference, span):
    if reference.bound is None:
        raise Problem("E_VECTOR_LENGTH", "Missing vector length", span)
    value = constant_bound(reference.bound)
    if not 0 <= value <= MAX_VECTOR_LENGTH:
        raise Problem("E_VECTOR_LENGTH", f"Vector length must be between 0 and {MAX_VECTOR_LENGTH}", span)
    return value


def digest(value):
    payload = json.dumps(value, sort_keys=True, separators=(",", ":"))
    return sha256(payload.encode("utf-8")).hexdigest()


def read_json(path):
    try:
        return json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, ValueError) as error:
        raise Problem("E_JSON", f"{path}: {error}") from error


def string_set(values):
    return (
        isinstance(values, list)
        and all(isinstance(value, str) for value in values)
        and len(values) == len(set(values))
    )


@dataclass(frozen=True)
class Node:
    kind: str
    value: str | int | bool | None
    type: str
    args: tuple
    span: object


@dataclass(frozen=True)
class Signature:
    name: str
    params: tuple
    returns: str
    effects: frozenset
    syntax: object
    base: str
    type_arguments: tuple

    @property
    def executable(self):
        return all("@" not in kind for kind in self.type_arguments)


@dataclass(frozen=True)
class Implementation:
    signature: Signature
    requires: tuple
    ensures: tuple
    bindings: tuple
    result: Node | None
    calls: frozenset


class Project:
    def __init__(self, root, overrides=None, *, check_bodies=True):
        self.root = Path(root)
        self.policy = read_json(self.root / "policy.json")
        self.layers = self.validate_policy()
        self.modules = {}
        self.types = {}
        self.enums = {}
        self.vectors = {}
        self.linear_types = {}
        self.templates = STANDARD_ENUMS.copy()
        self.functions = {}
        self.declarations = {}
        self.scenarios = {}
        self.properties = {}
        self.dependencies = set()
        self.refinements = {}
        self.implementations = {}
        for path in sorted(self.root.glob("*.amber")):
            source = (overrides or {}).get(path)
            if source is None:
                source = path.read_bytes().decode("utf-8-sig")
            module = Parser(source, path).module()
            if module.name == "sim" or module.name in self.modules:
                raise Problem("E_MODULE", f"Reserved or duplicate module {module.name}")
            if module.layer not in self.layers:
                raise Problem("E_LAYER", f"Unknown layer {module.layer} for {module.name}")
            self.modules[module.name] = module
        if not self.modules:
            raise Problem("E_MODULE", f"No .amber files in {self.root}")
        for module in self.modules.values():
            for decl in module.types:
                name = f"{module.name}.{decl.name}"
                if name in self.types or decl.name in PRIMITIVES | INDEXED_TYPES | STANDARD_ENUMS.keys():
                    raise Problem("E_DUPLICATE", f"Duplicate or reserved type {name}", decl.span)
                tags = {tag for tag, _ in decl.variants}
                if not decl.predicate and (not tags or len(tags) != len(decl.variants)):
                    raise Problem("E_ENUM", f"{name} needs unique, nonempty variants", decl.span)
                parameters = set(decl.parameters)
                if len(parameters) != len(decl.parameters) or parameters & (PRIMITIVES | INDEXED_TYPES | STANDARD_ENUMS.keys()):
                    raise Problem("E_TYPE_PARAMETER", f"Invalid type parameters of {name}", decl.span)
                self.types[name] = decl
                if decl.variants:
                    self.templates[name] = (decl.parameters, decl.variants)
        self.validate_enum_templates()
        for name, decl in self.types.items():
            if decl.variants and not decl.parameters:
                self.resolve_type(name.split(".")[0], TypeRef(name), decl.span)
        for module in self.modules.values():
            for fn in module.functions:
                self.declare(module, fn)
            for scenario in module.scenarios:
                fn = scenario.function
                self.declare(module, fn)
                if not 1 <= scenario.seeds <= 2**32:
                    raise Problem("E_SIMULATION", "Scenario needs between 1 and 2^32 seeds", fn.span)
                scenario_faults(scenario)
                self.scenarios[f"{module.name}.{fn.name}"] = scenario
            for test in module.properties:
                fn = test.function
                self.declare(module, fn)
                signature = self.functions[f"{module.name}.{fn.name}"]
                if not self.entrypoint(signature):
                    raise Problem("E_LINEAR_BOUNDARY", "Property inputs cannot contain linear values", fn.span)
                if not 1 <= test.cases <= 2**32:
                    raise Problem("E_PROPERTY", "Property requires between 1 and 2^32 cases", fn.span)
                self.properties[f"{module.name}.{fn.name}"] = test
        self.protocols = Protocols(self)
        for name, decl in self.types.items():
            if decl.predicate:
                checker = Checker(self, name.split(".")[0])
                self.refinements[name] = checker.expression(
                    decl.predicate, {"self": "Int"}, "Bool", spec=True,
                )
        if check_bodies:
            for name in self.declarations:
                self.implementations[name] = self.lower(name)
            templates = {
                name: {self.functions[callee].base for callee in impl.calls - BUILTINS.keys()}
                for name, impl in self.implementations.items()
            }
            self.call_order(templates)
            self.lower_instances()
            dependencies = {name: impl.calls - BUILTINS.keys() for name, impl in self.implementations.items()}
            self.order = self.call_order(dependencies)
            self.enum_order = self.enum_dependency_order()

    def lower(self, name):
        signature = self.functions[name]
        implementation = Checker(self, signature.base.split(".")[0]).function(signature)
        Ownership(self).verify(implementation)
        return implementation

    def lower_instances(self):
        pending = list(self.functions)
        while pending:
            name = pending.pop()
            if name in self.implementations:
                continue
            impl = self.lower(name)
            self.implementations[name] = impl
            pending.extend(sorted(impl.calls - BUILTINS.keys()))

    def validate_policy(self):
        layers = self.policy.get("layers") if isinstance(self.policy, dict) else None
        if not isinstance(layers, dict) or not layers or set(self.policy) != {"layers"}:
            raise Problem("E_POLICY", "policy.json must contain a nonempty layers object")
        known_effects = {"Foreign", "Schedule", *(effect for effect, _, _ in BUILTINS.values())}
        for name, rule in layers.items():
            if (not isinstance(rule, dict) or set(rule) != {"depends_on", "effects"}
                    or not string_set(rule["depends_on"]) or not string_set(rule["effects"])
                    or not set(rule["depends_on"]) <= layers.keys()
                    or not set(rule["effects"]) <= known_effects):
                raise Problem("E_POLICY", f"Invalid policy for layer {name}")
        return layers

    def check_dependency(self, source, target, span):
        if source == target:
            return
        origin, destination = self.modules[source].layer, self.modules[target].layer
        if origin != destination and destination not in self.layers[origin]["depends_on"]:
            raise Problem("E_ARCHITECTURE", f"Layer {origin} cannot depend on {destination}", span,
                          source=source, target=target)
        self.dependencies.add((source, target))

    def type_head(self, module, reference, span, parameters):
        name = reference.name
        if name == "Index":
            raise Problem("E_INDEX_TYPE", "Index is available directly in parameter and return annotations", span)
        if name == "Vector":
            vector_length(reference, span)
            return name
        if name in parameters or name in PRIMITIVES or name in STANDARD_ENUMS:
            full = name
        else:
            full = name if "." in name else f"{module}.{name}"
            if full not in self.types:
                raise Problem("E_TYPE", f"Unknown type {name}", span)
            self.check_dependency(module, full.split(".")[0], span)
        arity = len(self.templates[full][0]) if full in self.templates else 0
        if len(reference.arguments) != arity:
            raise Problem("E_TYPE_ARITY", f"{name} needs {arity} type arguments", span)
        return full

    def resolve_type(self, module, reference, span, parameters=None):
        parameters = parameters or {}
        full = self.type_head(module, reference, span, parameters)
        if full == "Vector":
            element = self.resolve_type(module, reference.arguments[0], span, parameters)
            return self.instantiate_vector(element, vector_length(reference, span), span)
        if full in parameters:
            return parameters[full]
        if full not in self.templates:
            return full
        arguments = tuple(self.resolve_type(module, arg, span, parameters) for arg in reference.arguments)
        return self.instantiate_enum(full, arguments, span)

    def instantiate_vector(self, element, length, span):
        if length > MAX_VECTOR_LENGTH:
            raise Problem("E_VECTOR_LENGTH", f"Combined vector length exceeds {MAX_VECTOR_LENGTH}", span)
        kind = f"Vector<{element},{length}>"
        if kind not in self.vectors:
            self.vectors[kind] = element, length
            self.enums[kind] = {"Items": (element,) * length}
        return kind

    def instantiate_enum(self, full, arguments, span):
        key = f"{full}<{','.join(arguments)}>" if arguments else full
        if key not in self.enums:
            formals, variants = self.templates[full]
            owner = full.split(".")[0] if full in self.types else None
            declaration = self.types.get(full)
            definition = declaration.span if declaration else span
            bindings = dict(zip(formals, arguments))
            self.enums[key] = {
                tag: tuple(self.resolve_type(owner, field, definition, bindings) for field in fields)
                for tag, fields in variants
            }
        return key

    def validate_enum_templates(self):
        edges = {}

        def inspect(owner, reference, span, parameters, dependencies):
            kind = self.type_head(owner, reference, span, parameters)
            if kind in self.templates:
                dependencies.add(kind)
            for argument in reference.arguments:
                inspect(owner, argument, span, parameters, dependencies)

        for name, declaration in self.types.items():
            if not declaration.variants:
                continue
            dependencies = set()
            owner = name.split(".")[0]
            for _, fields in declaration.variants:
                for field in fields:
                    inspect(owner, field, declaration.span, declaration.parameters, dependencies)
            edges[name] = dependencies

        visiting, visited = set(), set()

        def visit(name):
            if name in visiting:
                raise Problem("E_RECURSIVE_TYPE", f"Recursive enum payload involving {name}", self.types[name].span)
            if name in visited:
                return
            visiting.add(name)
            for dependency in sorted(edges.get(name, ())):
                visit(dependency)
            visiting.remove(name)
            visited.add(name)

        for name in edges:
            visit(name)

    def enum_dependency_order(self):
        visiting, visited, ordered = set(), set(), []

        def visit(name):
            if name in visiting:
                raise Problem("E_RECURSIVE_TYPE", f"Recursive enum payload involving {name}", self.types[name].span)
            if name in visited:
                return
            visiting.add(name)
            for fields in self.enums[name].values():
                for field in fields:
                    if field in self.enums:
                        visit(field)
            visiting.remove(name)
            visited.add(name)
            ordered.append(name)

        for name in self.enums:
            visit(name)
        return ordered

    def declare(self, module, fn):
        name = f"{module.name}.{fn.name}"
        if name in self.functions:
            raise Problem("E_DUPLICATE", f"Duplicate function {name}", fn.span)
        if len({param for param, _ in fn.params}) != len(fn.params):
            raise Problem("E_DUPLICATE", f"Duplicate parameter in {name}", fn.span)
        type_parameters = set(fn.parameters)
        if len(type_parameters) != len(fn.parameters) or type_parameters & (PRIMITIVES | INDEXED_TYPES | STANDARD_ENUMS.keys()):
            raise Problem("E_TYPE_PARAMETER", f"Invalid type parameters of {name}", fn.span)
        effects = frozenset(fn.effects)
        if len(effects) != len(fn.effects) or not effects <= set(self.layers[module.layer]["effects"]):
            raise Problem("E_EFFECT", f"Invalid effects for {name} in layer {module.layer}", fn.span,
                          declared=sorted(effects), allowed=self.layers[module.layer]["effects"])
        arguments = tuple(f"@{name}:{index}" for index, _ in enumerate(fn.parameters))
        signature = self.signature(name, name, fn, effects, arguments)
        if fn.external:
            self.validate_extern(signature)
        self.functions[name] = signature
        self.declarations[name] = signature

    def validate_extern(self, signature):
        fn = signature.syntax
        external = fn.external
        if fn.parameters:
            raise Problem("E_FOREIGN_ABI", "Go declarations cannot have type parameters", fn.span)
        if "Foreign" not in signature.effects:
            raise Problem("E_EFFECT", "A Go declaration must report the Foreign effect", fn.span)
        if external.package == "C" or not IMPORT_PATH.fullmatch(external.package):
            raise Problem("E_FOREIGN_IMPORT", f"Invalid Go package path {external.package!r}", fn.span)
        if not external.symbol[0].isupper():
            raise Problem("E_FOREIGN_IMPORT", f"Go symbol {external.symbol} is not exported", fn.span)
        kinds = [kind for _, kind in signature.params] + [signature.returns]
        for kind, abi in zip(kinds, (*external.inputs, external.output)):
            if abi not in GO_ABI or (kind != "Bool" if abi == "bool" else not self.integer(kind)):
                raise Problem("E_FOREIGN_ABI", f"Cannot map Amber {kind} to Go {abi}", fn.span)

    def signature(self, name, base, fn, effects, arguments):
        module = base.split(".")[0]
        bindings = dict(zip(fn.parameters, arguments))
        def representation(kind):
            return "Int" if kind.name == "Index" else self.resolve_type(module, kind, fn.span, bindings)

        params = tuple((param, representation(kind)) for param, kind in fn.params)
        returns = representation(fn.returns)
        return Signature(name, params, returns, effects, fn, base, arguments)

    def specialize(self, base, arguments):
        declaration = self.declarations[base]
        if arguments == declaration.type_arguments:
            return declaration
        name = f"{base}<{','.join(arguments)}>"
        if name not in self.functions:
            self.functions[name] = self.signature(name, base, declaration.syntax, declaration.effects, arguments)
        return self.functions[name]

    def call_order(self, graph):
        visiting, visited, ordered = set(), set(), []

        def visit(name):
            if name in visiting:
                raise Problem("E_RECURSION", f"Recursive call involving {name}", self.functions[name].syntax.span)
            if name in visited:
                return
            visiting.add(name)
            for callee in sorted(graph[name]):
                visit(callee)
            visiting.remove(name)
            visited.add(name)
            ordered.append(name)

        for name in sorted(graph):
            visit(name)
        return ordered

    def contract(self, name):
        sig = self.functions[name]
        contract = {
            "params": list(map(list, sig.params)), "returns": sig.returns,
            "effects": sorted(sig.effects), "requires": semantic(sig.syntax.requires),
            "ensures": semantic(sig.syntax.ensures),
        }
        if sig.syntax.parameters:
            contract["type_parameters"] = list(sig.syntax.parameters)
            contract["type_arguments"] = list(sig.type_arguments)
        if sig.syntax.external:
            contract["external"] = semantic(sig.syntax.external)
        indices = {param: semantic(kind.bound) for param, kind in (*sig.syntax.params, ("result", sig.syntax.returns))
                   if kind.name == "Index"}
        if indices:
            contract["indices"] = indices
        return contract

    def baseline(self):
        return {
            "schema": 11, "policy": self.policy,
            "modules": {name: mod.layer for name, mod in self.modules.items()},
            "types": {name: semantic(decl) for name, decl in self.types.items()},
            "contracts": {name: self.contract(name) for name in self.declarations},
            "scenarios": {name: semantic(scenario) for name, scenario in self.scenarios.items()},
            "properties": {name: semantic(test) for name, test in self.properties.items()},
            "protocols": {name: semantic(protocol) for name, protocol in self.protocols.declarations.items()},
        }

    def inspect(self):
        functions = {}
        for name, sig in self.declarations.items():
            entry = self.contract(name)
            entry["entrypoint"] = self.entrypoint(sig)
            if sig.syntax.body and name not in self.scenarios and name not in self.properties:
                entry["body_hash"] = digest(semantic(sig.syntax.body))
            try:
                impl = self.lower(name)
            except Problem as error:
                entry["diagnostic"] = error.data
            else:
                entry["calls"] = sorted(impl.calls)
                entry["ir"] = {"bindings": semantic(impl.bindings), "result": semantic(impl.result)}
            functions[name] = entry
        return {
            "dependencies": [list(edge) for edge in sorted(self.dependencies)],
            "types": self.baseline()["types"],
            "scenarios": self.baseline()["scenarios"],
            "properties": self.baseline()["properties"],
            "protocols": self.protocols.reports,
            "enum_instances": {
                kind: {tag: list(fields) for tag, fields in variants.items()}
                for kind, variants in self.enums.items()
            },
            "linear_types": sorted(kind for kind in self.enums if self.linear(kind)),
            "functions": functions,
        }

    def integer(self, kind):
        return kind == "Int" or kind in self.refinements or (
            kind in self.types and self.types[kind].predicate is not None
        )

    def opaque_linear(self, kind):
        base = self.types.get(kind.split("<", 1)[0])
        return base is not None and base.linear

    def linear(self, kind):
        if kind not in self.enums:
            return False
        if kind not in self.linear_types:
            self.linear_types[kind] = self.opaque_linear(kind) or any(
                self.linear(field) for fields in self.enums[kind].values() for field in fields
            )
        return self.linear_types[kind]

    def entrypoint(self, signature):
        return signature.executable and not any(
            self.linear(kind) for kind in (signature.returns, *(kind for _, kind in signature.params))
        )


class Checker:
    def __init__(self, project, module):
        self.project = project
        self.module = module
        self.calls = set()
        self.effects = frozenset()
        self.type_parameters = {}
        self.function_name = None

    def function(self, signature):
        self.effects = signature.effects
        self.function_name = signature.base
        fn = signature.syntax
        self.type_parameters = dict(zip(fn.parameters, signature.type_arguments))
        params = dict(signature.params)
        earlier = {}
        dependent = []
        for name, kind in fn.params:
            if kind.name == "Index":
                dependent.append(self.index_condition(name, kind.bound, earlier))
            earlier[name] = params[name]
        requires = (*dependent, *(self.expression(expr, params, "Bool", spec=True) for expr in fn.requires))
        post_scope = {**params, "result": signature.returns}
        ensures = tuple(self.expression(expr, post_scope, "Bool", spec=True) for expr in fn.ensures)
        if fn.returns.name == "Index":
            ensures = (self.index_condition("result", fn.returns.bound, params), *ensures)
        if fn.external:
            return Implementation(signature, requires, ensures, (), None, frozenset())
        bindings, result = self.block(fn.body, params, signature.returns)
        return Implementation(signature, requires, ensures, bindings, result, frozenset(self.calls))

    def index_condition(self, name, bound, scope):
        value = self.expression(bound, scope, "Int", spec=True)
        span = bound.span
        index = Node("name", name, "Int", (), span)
        zero = Node("int", 0, "Int", (), span)
        lower = Node("binary", "<=", "Bool", (zero, index), span)
        upper = Node("binary", "<", "Bool", (index, value), span)
        return Node("binary", "&&", "Bool", (lower, upper), span)

    def block(self, body, surrounding, expected):
        bindings, scope = [], surrounding.copy()
        for name, expr in body.bindings:
            if name in scope:
                raise Problem("E_DUPLICATE", f"Duplicate local {name}", expr.span)
            node = self.expression(expr, scope)
            bindings.append((name, node))
            scope[name] = node.type
        return tuple(bindings), self.expression(body.result, scope, expected)

    def expression(self, expr, scope, expected=None, *, spec=False):
        if expr.kind == "hole":
            raise Problem("E_HOLE", f"Unfilled hole ?{expr.value}", expr.span,
                          expected_type=expected, scope=scope, allowed_effects=[] if spec else sorted(self.effects))
        node = self.infer(expr, scope, expected, spec)
        if expected is None or expected == node.type:
            return node
        if expected == "Int" and self.project.integer(node.type):
            return Node("widen", None, "Int", (node,), node.span)
        if not spec and node.type == "Int" and self.project.integer(expected):
            return Node("refine", None, expected, (node,), node.span)
        raise Problem("E_TYPE", f"Expected {expected}, found {node.type}", node.span,
                      expected_type=expected, actual_type=node.type)

    def infer(self, expr, scope, expected, spec):
        kind, value, args, span = expr.kind, expr.value, expr.args, expr.span

        def read(child, target=None):
            return self.expression(child, scope, target, spec=spec)

        if kind in {"int", "bool"}:
            return Node(kind, value, "Int" if kind == "int" else "Bool", (), span)
        if kind == "name":
            if value in scope:
                return Node("name", value, scope[value], (), span)
            constructor = self.constructor(value, span)
            if constructor:
                return self.construct(constructor, args, span, read, spec=spec)
            raise Problem("E_NAME", f"Unknown value {value}", span)
        if kind == "generic_variant":
            enum = self.project.resolve_type(self.module, args[0], span, self.type_parameters)
            fields = self.project.enums.get(enum, {}).get(value)
            if fields is None:
                raise Problem("E_NAME", f"Unknown constructor {enum}.{value}", span)
            return self.construct((enum, value, fields), args[1:], span, read, spec=spec)
        if kind in {"call", "generic_call"}:
            constructor = None
            if kind == "call" and value not in self.project.declarations:
                constructor = self.constructor(value, span)
            if constructor:
                return self.construct(constructor, args, span, read, spec=spec)
            if spec:
                raise Problem("E_SPEC_CALL", "Contracts and refinements cannot call functions", span)
            return self.call(expr, read)
        if kind == "unary":
            target = "Bool" if value == "!" else "Int"
            return Node(kind, value, target, (read(args[0], target),), span)
        if kind == "binary":
            if value in {"==", "!="}:
                left = read(args[0])
                right = read(args[1])
                if left.type != right.type and not (
                    "Int" in {left.type, right.type} and all(self.project.integer(t) for t in (left.type, right.type))
                ):
                    raise Problem("E_TYPE", f"Cannot compare {left.type} with {right.type}", span)
                return Node(kind, value, "Bool", (left, right), span)
            target = "Bool" if value in {"&&", "||"} else "Int"
            returns = "Int" if value in {"+", "-", "*"} else "Bool"
            return Node(kind, value, returns, tuple(read(arg, target) for arg in args), span)
        if kind == "if":
            condition = read(args[0], "Bool")
            yes = read(args[1], expected)
            no = read(args[2], yes.type)
            return Node(kind, None, yes.type, (condition, yes, no), span)
        if kind in {"at", "concat"}:
            if spec:
                raise Problem("E_SPEC_CALL", f"{kind} is available in implementations", span)
            return self.vector_operation(kind, args, span, read)
        if kind == "parallel":
            if spec or "Schedule" not in self.effects:
                raise Problem("E_EFFECT", "parallel requires the Schedule effect in an implementation", span,
                              missing=["Schedule"])
            targets = self.project.enums[expected]["Both"] if expected and expected.startswith("Pair<") else (None, None)
            blocks = tuple(self.block(body, scope, target) for body, target in zip(args, targets))
            pair = self.project.instantiate_enum("Pair", tuple(result.type for _, result in blocks), span)
            return Node("parallel", None, pair, blocks, span)
        subject = read(args[0])
        variants = self.project.enums.get(subject.type)
        if not variants:
            raise Problem("E_MATCH", "match requires an enum value", span)
        self.check_representation(subject.type, span, "destructure", spec)
        tags = [tag for tag, _, _ in args[1]]
        missing = sorted(variants.keys() - set(tags))
        extra = sorted(set(tags) - variants.keys())
        if missing or extra or len(set(tags)) != len(tags):
            raise Problem("E_MATCH", "Match must cover each variant exactly once", span,
                          missing=missing, unknown=extra)
        arms = []
        target = expected
        for tag, names, arm in args[1]:
            fields = variants[tag]
            if len(names) != len(fields):
                raise Problem("E_MATCH", f"{tag} needs {len(fields)} pattern bindings", arm.span)
            if len(set(names)) != len(names) or set(names) & scope.keys():
                raise Problem("E_DUPLICATE", f"Duplicate pattern binding for {tag}", arm.span)
            arm_scope = {**scope, **dict(zip(names, fields))}
            node = self.expression(arm, arm_scope, target, spec=spec)
            target = node.type
            arms.append((tag, names, node))
        return Node("match", None, target, (subject, tuple(arms)), span)

    def vector_operation(self, kind, args, span, read):
        first = read(args[0])
        layout = self.project.vectors.get(first.type)
        if layout is None:
            raise Problem("E_TYPE", f"{kind} needs a vector", span)
        element, length = layout
        if kind == "at":
            if length == 0:
                raise Problem("E_INDEX", "Cannot index an empty vector", span)
            if self.project.linear(first.type):
                raise Problem("E_LINEAR_INDEX", "Destructure a linear vector to consume its fields", span)
            return Node(kind, length, element, (first, read(args[1], "Int")), span)
        second = read(args[1])
        other = self.project.vectors.get(second.type)
        if other is None or element != other[0]:
            raise Problem("E_TYPE", "concat needs two vectors with the same element type", span)
        returns = self.project.instantiate_vector(element, length + other[1], span)
        return Node(kind, element, returns, (first, second), span)

    def constructor(self, value, span):
        if "." not in value:
            return None
        prefix, tag = value.rsplit(".", 1)
        enum = prefix if "." in prefix else f"{self.module}.{prefix}"
        variants = self.project.enums.get(enum)
        if variants and tag in variants:
            self.project.check_dependency(self.module, enum.split(".")[0], span)
            return enum, tag, variants[tag]
        return None

    def construct(self, constructor, values, span, read, *, spec):
        enum, tag, fields = constructor
        self.check_representation(enum, span, "construct", spec)
        if len(values) != len(fields):
            raise Problem("E_ARITY", f"{enum}.{tag} needs {len(fields)} payload values", span)
        args = tuple(read(value, kind) for value, kind in zip(values, fields))
        return Node("variant", tag, enum, args, span)

    def check_representation(self, kind, span, operation, spec):
        if self.project.opaque_linear(kind) and kind.split(".", 1)[0] != self.module:
            raise Problem("E_LINEAR_PRIVATE", f"Linear representation of {kind} is private to its module", span,
                          type=kind)
        if not spec:
            self.project.protocols.check_access(self.function_name, kind, operation, span)

    def call(self, expr, read):
        name = expr.value if "." in expr.value else f"{self.module}.{expr.value}"
        reference, values = (expr.args[0], expr.args[1:]) if expr.kind == "generic_call" else (None, expr.args)
        references = reference.arguments if reference else ()
        if name in BUILTINS:
            if reference:
                raise Problem("E_TYPE_ARITY", f"{name} does not take type arguments", expr.span)
            effect, params, returns = BUILTINS[name]
            if returns == "Option<Int>":
                self.project.instantiate_enum("Option", ("Int",), expr.span)
            effects = {effect}
        else:
            sig = self.project.declarations.get(name)
            if not sig:
                raise Problem("E_NAME", f"Unknown function {name}", expr.span)
            self.project.check_dependency(self.module, name.split(".")[0], expr.span)
            arity = len(sig.type_arguments)
            if len(references) != arity:
                raise Problem("E_TYPE_ARITY", f"{name} needs {arity} type arguments", expr.span)
            if references:
                arguments = tuple(self.project.resolve_type(self.module, ref, expr.span, self.type_parameters)
                                  for ref in references)
                sig = self.project.specialize(name, arguments)
            name = sig.name
            effects, params, returns = sig.effects, sig.params, sig.returns
        if not effects <= self.effects:
            raise Problem("E_EFFECT", f"Call to {name} needs undeclared effects", expr.span,
                          missing=sorted(effects - self.effects))
        if len(params) != len(values):
            raise Problem("E_ARITY", f"{name} needs {len(params)} arguments", expr.span)
        args = tuple(read(arg, kind) for arg, (_, kind) in zip(values, params))
        self.calls.add(name)
        return Node("call", name, returns, args, expr.span)
