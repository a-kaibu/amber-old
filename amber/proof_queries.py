"""Map supported verification conditions to the proof kernel's input language."""

import z3

from .proof_kernel import Unsupported, add_rows, branches


def is_datatype(sort):
    return sort.kind() == z3.Z3_DATATYPE_SORT


def opcode(node):
    return node.decl().kind() if z3.is_app(node) else None


def declared_variant(sort, declaration, lookup):
    for index in range(sort.num_constructors()):
        if declaration == lookup(index):
            return index
    raise Unsupported("unknown datatype declaration")


def rewrite_datatypes(node, cache):
    key = node
    if key in cache:
        return cache[key]
    if not z3.is_app(node) or not node.num_args():
        return node
    terms = [rewrite_datatypes(child, cache) for child in node.children()]
    op = opcode(node)
    result = node
    if op == z3.Z3_OP_ITE and (z3.is_true(terms[0]) or z3.is_false(terms[0])):
        result = terms[1] if z3.is_true(terms[0]) else terms[2]
    elif op in {z3.Z3_OP_DT_RECOGNISER, z3.Z3_OP_DT_IS, z3.Z3_OP_DT_ACCESSOR}:
        term = terms[0]
        if opcode(term) == z3.Z3_OP_DT_CONSTRUCTOR:
            sort = term.sort()
            index = declared_variant(sort, term.decl(), sort.constructor)
            if op != z3.Z3_OP_DT_ACCESSOR:
                tested = declared_variant(sort, node.decl(), sort.recognizer)
                result = z3.BoolVal(index == tested, ctx=node.ctx)
            else:
                for position in range(term.num_args()):
                    if node.decl() == sort.accessor(index, position):
                        result = term.arg(position)
                        break
    if z3.eq(result, node) and any(not z3.eq(a, b) for a, b in zip(terms, node.children())):
        result = node.decl()(*terms)
    cache[key] = result
    return result


class QueryFormula:
    def __init__(self, assertions, *, abstract=False):
        self.nodes = {}
        self.variables = {}
        self.opaque_ids = {}
        self.abstract = abstract
        self.splits = 0
        self.tags = {}
        self.rewrites = {}
        statements = [self.boolean(assertion) for assertion in assertions]
        self.branches = branches(("and", *statements, *self.tags.values()))

    def variable(self, node, boolean, *, opaque=False):
        if opaque:
            index = self.opaque_ids.setdefault(node.get_id(), len(self.opaque_ids))
            source = f"term:{index}"
        else:
            source = f"const:{node.decl().name()}"
        name = f"{node.sort()}:{source}"
        self.variables[name] = boolean
        self.nodes[name] = node
        return name

    def boolean_variable(self, node, *, opaque=False):
        name = self.variable(node, True, opaque=opaque)
        return ("le", (((name, -1),), -1))

    def boolean(self, node):
        node = rewrite_datatypes(node, self.rewrites)
        if z3.is_true(node) or z3.is_false(node):
            return z3.is_true(node)
        if not z3.is_app(node):
            raise Unsupported("quantified or bound-variable formula")
        op = node.decl().kind()
        if op == z3.Z3_OP_UNINTERPRETED and node.num_args() == 0 and z3.is_bool(node):
            return self.boolean_variable(node)
        if op in {z3.Z3_OP_AND, z3.Z3_OP_OR, z3.Z3_OP_NOT}:
            operator = {z3.Z3_OP_AND: "and", z3.Z3_OP_OR: "or", z3.Z3_OP_NOT: "not"}[op]
            return (operator, *(self.boolean(child) for child in node.children()))
        if op == z3.Z3_OP_IMPLIES:
            left, right = map(self.boolean, node.children())
            return ("or", ("not", left), right)
        if op == z3.Z3_OP_ITE and z3.is_bool(node):
            condition, yes, no = map(self.boolean, node.children())
            return ("or", ("and", condition, yes), ("and", ("not", condition), no))
        if op in {z3.Z3_OP_EQ, z3.Z3_OP_DISTINCT, z3.Z3_OP_XOR} and node.num_args() == 2:
            left, right = node.children()
            equality = self.equality(left, right)
            return equality if op == z3.Z3_OP_EQ else ("not", equality)
        if op in {z3.Z3_OP_LE, z3.Z3_OP_LT, z3.Z3_OP_GE, z3.Z3_OP_GT}:
            left, right = node.children()
            if op in {z3.Z3_OP_GE, z3.Z3_OP_GT}:
                left, right = right, left
            return self.compare(left, right, strict=op in {z3.Z3_OP_LT, z3.Z3_OP_GT})
        if self.abstract and op in {z3.Z3_OP_DT_RECOGNISER, z3.Z3_OP_DT_IS}:
            value = node.arg(0)
            index = declared_variant(value.sort(), node.decl(), value.sort().recognizer)
            return self.tag(value, index)
        if self.abstract and op in {z3.Z3_OP_UNINTERPRETED, z3.Z3_OP_DT_ACCESSOR}:
            return self.boolean_variable(node, opaque=True)
        raise Unsupported("Boolean formula uses an unsupported theory or operator")

    def equality(self, left, right):
        left = rewrite_datatypes(left, self.rewrites)
        right = rewrite_datatypes(right, self.rewrites)
        if z3.eq(left, right):
            return True
        if z3.is_bool(left):
            left, right = self.boolean(left), self.boolean(right)
            return ("or", ("and", left, right), ("and", ("not", left), ("not", right)))
        split = self.split(left, right, self.equality)
        if split is not None:
            return split
        if z3.is_int(left):
            return ("and", self.compare(left, right), self.compare(right, left))
        if all(z3.is_app_of(term, z3.Z3_OP_DT_CONSTRUCTOR) for term in (left, right)):
            return left.decl() == right.decl() and (
                "and", *(self.equality(a, b) for a, b in zip(left.children(), right.children()))
            )
        if self.abstract and is_datatype(left.sort()):
            sort = left.sort()
            if sort.num_constructors() > 32:
                raise Unsupported("datatype constructor limit exceeded")
            arms = []
            for index in range(sort.num_constructors()):
                declaration = sort.constructor(index)
                guards = [self.tag(left, index), self.tag(right, index)]
                if False not in guards:
                    for position in range(declaration.arity()):
                        accessor = sort.accessor(index, position)
                        guards.append(self.equality(accessor(left), accessor(right)))
                arms.append(("and", *guards))
            return ("or", *arms)
        if self.abstract:
            return self.boolean_variable(left == right, opaque=True)
        raise Unsupported("equality over an unsupported type")

    def tag(self, value, index):
        value = rewrite_datatypes(value, self.rewrites)
        sort = value.sort()
        if opcode(value) == z3.Z3_OP_ITE:
            condition, first, second = value.children()
            predicate = self.boolean(condition)
            return ("or", ("and", predicate, self.tag(first, index)),
                    ("and", ("not", predicate), self.tag(second, index)))
        if opcode(value) == z3.Z3_OP_DT_CONSTRUCTOR:
            return value.decl() == sort.constructor(index)
        if sort.num_constructors() == 1:
            return index == 0
        name = f"tag:{self.opaque_ids.setdefault(value.get_id(), len(self.opaque_ids))}"
        # Retain the term so Z3 cannot reuse its local AST identifier.
        self.nodes[name] = value
        self.tags[name] = ("and", ("le", (((name, -1),), 0)),
                           ("le", (((name, 1),), sort.num_constructors() - 1)))
        return ("and", ("le", (((name, 1),), index)), ("le", (((name, -1),), -index)))

    def split(self, left, right, translate):
        pending = [right, left]
        seen = set()
        while pending:
            node = pending.pop()
            if node.get_id() in seen or not z3.is_app(node):
                continue
            seen.add(node.get_id())
            if not z3.is_app_of(node, z3.Z3_OP_ITE):
                pending.extend(reversed(node.children()))
                continue
            self.splits += 1
            if self.splits > 64:
                raise Unsupported("too many conditional integer or constructor terms")
            condition, yes, no = node.children()
            selected = self.boolean(condition)
            first = translate(z3.substitute(left, (node, yes)), z3.substitute(right, (node, yes)))
            second = translate(z3.substitute(left, (node, no)), z3.substitute(right, (node, no)))
            return ("or", ("and", selected, first), ("and", ("not", selected), second))
        return None

    def compare(self, left, right, *, strict=False):
        left = rewrite_datatypes(left, self.rewrites)
        right = rewrite_datatypes(right, self.rewrites)
        split = self.split(left, right, lambda a, b: self.compare(a, b, strict=strict))
        if split is not None:
            return split
        terms, constant = add_rows(self.linear(left), self.linear(right), right_scale=-1)
        return ("le", (terms, -constant - int(strict)))

    def linear(self, node):
        node = rewrite_datatypes(node, self.rewrites)
        if not z3.is_int(node) or not z3.is_app(node):
            raise Unsupported("non-integer or bound term")
        if z3.is_int_value(node):
            return (), node.as_long()
        op = node.decl().kind()
        if op == z3.Z3_OP_UNINTERPRETED and node.num_args() == 0:
            return ((self.variable(node, False), 1),), 0
        if op in {z3.Z3_OP_ADD, z3.Z3_OP_SUB, z3.Z3_OP_UMINUS}:
            total = (), 0
            for index, operand in enumerate(node.children()):
                scale = -1 if op == z3.Z3_OP_UMINUS or (op == z3.Z3_OP_SUB and index != 0) else 1
                total = add_rows(total, self.linear(operand), right_scale=scale)
            return total
        if op == z3.Z3_OP_MUL:
            total = (), 1
            for operand in node.children():
                terms, constant = self.linear(operand)
                if terms and total[0]:
                    raise Unsupported("product of nonconstant terms")
                total = (add_rows(((), 0), (terms, constant), right_scale=total[1])
                         if terms else add_rows(((), 0), total, right_scale=constant))
            return total
        if self.abstract and op in {z3.Z3_OP_UNINTERPRETED, z3.Z3_OP_DT_ACCESSOR}:
            return ((self.variable(node, False, opaque=True), 1),), 0
        raise Unsupported("integer term uses an unsupported operator")

    def witness(self, model):
        values = {}
        for name, node in self.nodes.items():
            value = model.eval(node, model_completion=True)
            values[name] = int(z3.is_true(value)) if self.variables[name] else value.as_long()
        return values
