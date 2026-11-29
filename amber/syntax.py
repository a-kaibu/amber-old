from dataclasses import dataclass, fields, is_dataclass
import json
from pathlib import Path
import re


@dataclass(frozen=True)
class Span:
    file: str
    line: int
    column: int
    start: int
    end: int


class Problem(Exception):
    def __init__(self, code, message, span=None, **details):
        super().__init__(message)
        self.data = {"code": code, "message": message, **details}
        if span:
            self.data["location"] = {
                "file": span.file, "line": span.line, "column": span.column,
            }


@dataclass(frozen=True)
class Token:
    text: str
    span: Span


@dataclass(frozen=True)
class Expr:
    kind: str
    value: str | int | bool | None
    args: tuple
    span: Span


@dataclass(frozen=True)
class TypeRef:
    name: str
    arguments: tuple["TypeRef", ...] = ()
    bound: Expr | None = None


@dataclass(frozen=True)
class Body:
    bindings: tuple
    result: Expr
    span: Span


@dataclass(frozen=True)
class TypeDecl:
    name: str
    predicate: Expr | None
    variants: tuple[tuple[str, tuple[TypeRef, ...]], ...]
    span: Span
    parameters: tuple[str, ...] = ()
    linear: bool = False


@dataclass(frozen=True)
class External:
    mode: str
    package: str
    symbol: str
    inputs: tuple[str, ...]
    output: str


@dataclass(frozen=True)
class Function:
    name: str
    params: tuple
    returns: TypeRef
    effects: tuple[str, ...]
    requires: tuple[Expr, ...]
    ensures: tuple[Expr, ...]
    body: Body | None
    span: Span
    parameters: tuple[str, ...] = ()
    external: External | None = None


@dataclass(frozen=True)
class Scenario:
    function: Function
    seeds: int
    failed_writes: tuple[int, ...]
    faults: tuple = ()


@dataclass(frozen=True)
class Property:
    function: Function
    cases: int


@dataclass(frozen=True)
class Transition:
    action: str
    source: str
    target: str
    span: Span


@dataclass(frozen=True)
class Protocol:
    name: str
    states: tuple[str, ...]
    initial: str
    start: str
    terminals: tuple[str, ...]
    forbidden: tuple[str, ...]
    transitions: tuple[Transition, ...]
    finishes: tuple[tuple[str, str], ...]
    span: Span


@dataclass(frozen=True)
class Module:
    name: str
    layer: str
    types: tuple[TypeDecl, ...]
    functions: tuple[Function, ...]
    scenarios: tuple[Scenario, ...]
    properties: tuple[Property, ...]
    protocols: tuple[Protocol, ...]
    path: Path
    source: str


def semantic(value):
    """Serialize syntax without source locations or formatting."""
    if is_dataclass(value):
        return {item.name: semantic(getattr(value, item.name))
                for item in fields(value) if item.name != "span"}
    if isinstance(value, (tuple, list)):
        return [semantic(item) for item in value]
    return value


TOKEN = re.compile(r'"(?:[^"\\\r\n]|\\.)*"|//[^\n]*|\s+|[A-Za-z_][A-Za-z_0-9]*|[0-9]+|->|=>|::|==|!=|<=|>=|&&|\|\||[{}():;,.?=+*<>!\-]|.', re.DOTALL)
IDENTIFIER = re.compile(r"[A-Za-z_][A-Za-z_0-9]*\Z")
KEYWORDS = set("module layer type enum where fn effects requires ensures let return "
               "if else match true false self result extern go checked trusted as parallel and "
               "simulation seeds fail_writes faults invariant property cases expect linear at concat "
               "protocol states initial via terminal forbid transition finish".split())
PRECEDENCE = {"||": 1, "&&": 2, "==": 3, "!=": 3, "<": 4, "<=": 4,
              ">": 4, ">=": 4, "+": 5, "-": 5, "*": 6}


class Parser:
    def __init__(self, source, path):
        self.tokens = []
        line, column = 1, 1
        for match in TOKEN.finditer(source):
            value = match[0]
            if not value.isspace() and not value.startswith("//"):
                self.tokens.append(Token(value, Span(str(path), line, column, *match.span())))
            newlines = value.count("\n")
            if newlines:
                line += newlines
                column = len(value.rsplit("\n", 1)[1]) + 1
            else:
                column += len(value)
        self.tokens.append(Token("", Span(str(path), line, column, len(source), len(source))))
        self.index = 0
        self.source = source
        self.path = Path(path)

    @property
    def token(self):
        return self.tokens[self.index]

    def take(self):
        token = self.token
        if not token.text:
            self.fail("Unexpected end of input")
        self.index += 1
        return token

    def fail(self, message):
        found = repr(self.token.text) if self.token.text else "end of input"
        raise Problem("E_PARSE", f"{message}, found {found}", self.token.span)

    def accept(self, value):
        if self.token.text == value:
            self.take()
            return True
        return False

    def expect(self, value):
        if self.token.text != value:
            self.fail(f"Expected {value!r}")
        return self.take()

    def identifier(self):
        if not IDENTIFIER.fullmatch(self.token.text) or self.token.text in KEYWORDS:
            self.fail("Expected identifier")
        return self.take().text

    def qualified(self):
        name = self.identifier()
        while self.accept("."):
            name += "." + self.identifier()
        return name

    def sequence(self, closing, read):
        values = []
        while self.token.text != closing:
            values.append(read())
            if not self.accept(","):
                break
        self.expect(closing)
        return tuple(values)

    def module(self):
        self.expect("module")
        name = self.identifier()
        self.expect("layer")
        layer = self.identifier()
        self.expect(";")
        types, functions, scenarios, properties, protocols = [], [], [], [], []
        while self.token.text:
            start = self.token.span
            if self.accept("type"):
                name_type = self.identifier()
                self.expect("=")
                self.expect("Int")
                self.expect("where")
                types.append(TypeDecl(name_type, self.expression(), (), start))
                self.expect(";")
            elif self.token.text in {"enum", "linear"}:
                linear = self.accept("linear")
                self.expect("enum")
                name_type = self.identifier()
                parameters = self.type_parameters()
                self.expect("{")
                types.append(TypeDecl(name_type, None, self.sequence("}", self.variant), start, parameters, linear))
            elif self.accept("fn"):
                functions.append(self.function(start))
            elif self.accept("extern"):
                functions.append(self.external_function(start))
            elif self.accept("simulation"):
                scenarios.append(self.scenario(start))
            elif self.accept("property"):
                properties.append(self.property_test(start))
            elif self.accept("protocol"):
                protocols.append(self.protocol(start))
            else:
                self.fail("Expected type, enum, fn, extern, simulation, property, or protocol")
        return Module(name, layer, tuple(types), tuple(functions), tuple(scenarios), tuple(properties),
                      tuple(protocols), self.path, self.source)

    def protocol(self, span):
        name = self.identifier()
        self.expect("{")
        self.expect("states")
        self.expect("{")
        states = self.sequence("}", self.identifier)
        self.expect("initial")
        initial = self.identifier()
        self.expect("via")
        start = self.identifier()
        self.expect(";")
        self.expect("terminal")
        self.expect("{")
        terminals = self.sequence("}", self.identifier)
        forbidden = ()
        if self.accept("forbid"):
            self.expect("{")
            forbidden = self.sequence("}", self.identifier)
        transitions, finishes = [], []
        while self.token.text in {"transition", "finish"}:
            token = self.take()
            action = self.identifier()
            self.expect(":")
            origin = self.identifier()
            if token.text == "transition":
                self.expect("->")
                transitions.append(Transition(action, origin, self.identifier(), token.span))
            else:
                finishes.append((action, origin))
            self.expect(";")
        self.expect("}")
        return Protocol(name, states, initial, start, terminals, forbidden, tuple(transitions), tuple(finishes), span)

    def parameter(self):
        name = self.identifier()
        self.expect(":")
        return name, self.type_ref()

    def type_ref(self):
        name = self.qualified()
        if name in {"Index", "Vector"}:
            return self.indexed_type(name)
        return TypeRef(name, self.type_arguments() if self.token.text == "<" else ())

    def indexed_type(self, name):
        self.expect("<")
        arguments = ()
        if name == "Vector":
            arguments = (self.type_ref(),)
            self.expect(",")
        bound = self.bound_expression()
        self.expect(">")
        return TypeRef(name, arguments, bound)

    def bound_expression(self, minimum=5):
        span = self.token.span
        if self.accept("-"):
            left = Expr("unary", "-", (self.bound_expression(7),), span)
        elif self.accept("("):
            left = self.bound_expression()
            self.expect(")")
        elif self.token.text.isascii() and self.token.text.isdecimal():
            left = Expr("int", self.natural(), (), span)
        else:
            left = Expr("name", self.identifier(), (), span)
        while self.token.text in {"+", "-", "*"} and PRECEDENCE[self.token.text] >= minimum:
            op = self.take()
            right = self.bound_expression(PRECEDENCE[op.text] + 1)
            left = Expr("binary", op.text, (left, right), op.span)
        return left

    def type_arguments(self):
        self.expect("<")
        if self.token.text == ">":
            self.fail("Expected a type argument")
        return self.sequence(">", self.type_ref)

    def type_parameters(self):
        if not self.accept("<"):
            return ()
        if self.token.text == ">":
            self.fail("Expected a type parameter")
        return self.sequence(">", self.identifier)

    def variant(self):
        tag = self.identifier()
        fields = self.sequence(")", self.type_ref) if self.accept("(") else ()
        return tag, fields

    def external_function(self, span):
        self.expect("go")
        if self.token.text not in {"checked", "trusted"}:
            self.fail("Expected checked or trusted")
        mode = self.take().text
        token = self.token
        if not token.text.startswith('"'):
            self.fail("Expected a quoted Go import path")
        try:
            package = json.loads(self.take().text)
        except ValueError as error:
            raise Problem("E_PARSE", "Invalid quoted Go import path", token.span) from error
        symbol = self.identifier()
        self.expect("fn")
        return self.function(span, (mode, package, symbol))

    def external_parameter(self):
        name, kind = self.parameter()
        self.expect("as")
        return name, kind, self.identifier()

    def natural(self):
        if not self.token.text.isascii() or not self.token.text.isdecimal():
            self.fail("Expected a nonnegative decimal integer")
        token = self.take()
        if len(token.text) > 1000:
            raise Problem("E_PARSE", "Integer literal exceeds 1000 digits", token.span)
        return int(token.text)

    def scenario(self, span):
        name = self.identifier()
        effects = self.effects()
        self.expect("{")
        self.expect("seeds")
        seeds = self.natural()
        self.expect(";")
        writes = ()
        if self.accept("fail_writes"):
            self.expect("{")
            writes = self.sequence("}", self.natural)
        faults = []
        if self.accept("faults"):
            self.expect("{")
            while not self.accept("}"):
                kind = self.identifier()
                self.expect("(")
                faults.append((kind, self.sequence(")", self.natural)))
                self.expect(";")
        self.expect("invariant")
        result = self.expression()
        self.expect(";")
        self.expect("}")
        body = Body((), result, span)
        return Scenario(Function(name, (), TypeRef("Bool"), effects, (), (), body, span), seeds, writes, tuple(faults))

    def property_test(self, span):
        name = self.identifier()
        self.expect("(")
        params = self.sequence(")", self.parameter)
        effects = self.effects()
        requires = []
        while self.accept("requires"):
            requires.append(self.expression())
            self.expect(";")
        self.expect("{")
        self.expect("cases")
        count = self.natural()
        self.expect(";")
        self.expect("expect")
        result = self.expression()
        self.expect(";")
        self.expect("}")
        body = Body((), result, span)
        return Property(Function(name, params, TypeRef("Bool"), effects, tuple(requires), (), body, span), count)

    def effects(self):
        self.expect("effects")
        self.expect("{")
        return self.sequence("}", self.qualified)

    def function(self, span, external=None):
        name = self.identifier()
        parameters = self.type_parameters()
        self.expect("(")
        params = self.sequence(")", self.external_parameter if external else self.parameter)
        self.expect("->")
        returns = self.type_ref()
        if external:
            self.expect("as")
            external = External(*external, tuple(abi for _, _, abi in params), self.identifier())
            params = tuple((param, kind) for param, kind, _ in params)
        effects = self.effects()
        if external:
            self.expect("{")
        requires, ensures = [], []
        while self.token.text in {"requires", "ensures"}:
            clauses = requires if self.take().text == "requires" else ensures
            clauses.append(self.expression())
            self.expect(";")
        if external:
            self.expect("}")
        body = None if external else self.body()
        return Function(name, params, returns, effects, tuple(requires), tuple(ensures), body, span, parameters, external)

    def body(self):
        start = self.expect("{").span
        bindings = []
        while self.accept("let"):
            name = self.identifier()
            self.expect("=")
            bindings.append((name, self.expression()))
            self.expect(";")
        self.expect("return")
        result = self.expression()
        self.expect(";")
        end = self.expect("}").span.end
        return Body(tuple(bindings), result, Span(start.file, start.line, start.column, start.start, end))

    def replacement(self):
        body = self.body()
        if self.token.text:
            self.fail("Expected end of replacement body")
        return body

    def arm(self):
        tag = self.identifier()
        names = self.sequence(")", self.identifier) if self.accept("(") else ()
        self.expect("=>")
        return tag, names, self.expression()

    def expression(self, minimum=1):
        span = self.token.span
        if self.token.text in {"-", "!"}:
            left = Expr("unary", self.take().text, (self.expression(7),), span)
        elif self.accept("("):
            left = self.expression()
            self.expect(")")
        elif self.accept("if"):
            condition = self.expression()
            self.expect("{")
            yes = self.expression()
            self.expect("}")
            self.expect("else")
            self.expect("{")
            no = self.expression()
            self.expect("}")
            left = Expr("if", None, (condition, yes, no), span)
        elif self.accept("match"):
            subject = self.expression()
            self.expect("{")
            left = Expr("match", None, (subject, self.sequence("}", self.arm)), span)
        elif self.accept("parallel"):
            first = self.body()
            self.expect("and")
            left = Expr("parallel", None, (first, self.body()), span)
        elif self.token.text in {"at", "concat"}:
            operation = self.take().text
            self.expect("(")
            first = self.expression()
            self.expect(",")
            second = self.expression()
            self.expect(")")
            left = Expr(operation, None, (first, second), span)
        elif self.accept("?"):
            left = Expr("hole", self.identifier(), (), span)
        elif self.token.text in {"true", "false"}:
            left = Expr("bool", self.take().text == "true", (), span)
        elif self.token.text.isascii() and self.token.text.isdecimal():
            left = Expr("int", self.natural(), (), span)
        else:
            name = self.take().text if self.token.text in {"self", "result"} else self.qualified()
            if self.accept("::"):
                reference = self.indexed_type(name) if name in {"Index", "Vector"} else TypeRef(
                    name, self.type_arguments(),
                )
                if self.accept("."):
                    tag = self.identifier()
                    values = self.sequence(")", self.expression) if self.accept("(") else ()
                    left = Expr("generic_variant", tag, (reference, *values), span)
                else:
                    self.expect("(")
                    values = self.sequence(")", self.expression)
                    left = Expr("generic_call", name, (reference, *values), span)
            elif self.accept("("):
                left = Expr("call", name, self.sequence(")", self.expression), span)
            else:
                left = Expr("name", name, (), span)
        while PRECEDENCE.get(self.token.text, 0) >= minimum:
            operator = self.take()
            right = self.expression(PRECEDENCE[operator.text] + 1)
            left = Expr("binary", operator.text, (left, right), operator.span)
        return left
