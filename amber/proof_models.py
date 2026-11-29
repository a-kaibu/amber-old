import z3

from .proof_kernel import Unsupported
from .proof_queries import declared_variant, is_datatype, opcode


def constants(assertions):
    pending = list(reversed(assertions))
    seen = set()
    names = {}
    while pending:
        term = pending.pop()
        if term in seen:
            continue
        seen.add(term)
        if opcode(term) == z3.Z3_OP_UNINTERPRETED and term.num_args() == 0:
            names[key(term)] = term
        elif z3.is_app(term):
            pending.extend(reversed(term.children()))
    return names


def key(term):
    return f"{term.sort()}:{term.decl().name()}"


def encode(term):
    sort = term.sort()
    if sort.kind() == z3.Z3_BOOL_SORT:
        return z3.is_true(term)
    if sort.kind() == z3.Z3_INT_SORT:
        return term.as_long()
    if is_datatype(sort):
        index = declared_variant(sort, term.decl(), sort.constructor)
        return {"variant": index, "fields": [encode(field) for field in term.children()]}
    if sort.kind() == z3.Z3_UNINTERPRETED_SORT:
        return str(term)
    raise Unsupported("unsupported model witness sort")


def decode(sort, value):
    kind = sort.kind()
    if kind == z3.Z3_BOOL_SORT and type(value) is bool:
        return value
    if kind == z3.Z3_INT_SORT and type(value) is int:
        return value
    if kind == z3.Z3_UNINTERPRETED_SORT and type(value) is str:
        return value
    if is_datatype(sort) and type(value) is dict and value.keys() == {"variant", "fields"}:
        index, fields = value["variant"], value["fields"]
        if type(index) is int and 0 <= index < sort.num_constructors() and type(fields) is list:
            constructor = sort.constructor(index)
            if len(fields) == constructor.arity():
                return index, tuple(decode(constructor.domain(i), field) for i, field in enumerate(fields))
    raise Unsupported("invalid typed model witness")


def evaluate(term, environment):
    if z3.is_true(term) or z3.is_false(term):
        return z3.is_true(term)
    if z3.is_int_value(term):
        return term.as_long()
    op = opcode(term)
    if op == z3.Z3_OP_UNINTERPRETED and term.num_args() == 0:
        return environment[key(term)]
    if op == z3.Z3_OP_AND:
        return all(evaluate(child, environment) for child in term.children())
    if op == z3.Z3_OP_OR:
        return any(evaluate(child, environment) for child in term.children())
    if op == z3.Z3_OP_IMPLIES:
        return not evaluate(term.arg(0), environment) or evaluate(term.arg(1), environment)
    if op == z3.Z3_OP_ITE:
        index = 1 if evaluate(term.arg(0), environment) else 2
        return evaluate(term.arg(index), environment)
    if op is None:
        raise Unsupported("quantified model witnesses are unsupported")
    values = [evaluate(child, environment) for child in term.children()]
    if op == z3.Z3_OP_DT_CONSTRUCTOR:
        return declared_variant(term.sort(), term.decl(), term.sort().constructor), tuple(values)
    if op in {z3.Z3_OP_DT_RECOGNISER, z3.Z3_OP_DT_IS, z3.Z3_OP_DT_ACCESSOR}:
        index, fields = values[0]
        sort = term.arg(0).sort()
        if op != z3.Z3_OP_DT_ACCESSOR:
            return term.decl() == sort.recognizer(index)
        for position, field in enumerate(fields):
            if term.decl() == sort.accessor(index, position):
                return field
        raise Unsupported("model witness uses a selector outside its constructor")
    if op == z3.Z3_OP_ADD:
        return sum(values)
    if op == z3.Z3_OP_MUL:
        result = 1
        for factor in values:
            result *= factor
        return result
    if op == z3.Z3_OP_SUB:
        return values[0] - sum(values[1:])
    if op == z3.Z3_OP_UMINUS:
        return -values[0]
    if op == z3.Z3_OP_NOT:
        return not values[0]
    if op in {z3.Z3_OP_EQ, z3.Z3_OP_DISTINCT, z3.Z3_OP_XOR, z3.Z3_OP_LE, z3.Z3_OP_GE, z3.Z3_OP_LT, z3.Z3_OP_GT}:
        left, right = values
        match op:
            case z3.Z3_OP_EQ: return left == right
            case z3.Z3_OP_DISTINCT | z3.Z3_OP_XOR: return left != right
            case z3.Z3_OP_LE: return left <= right
            case z3.Z3_OP_GE: return left >= right
            case z3.Z3_OP_LT: return left < right
            case z3.Z3_OP_GT: return left > right
    raise Unsupported("unsupported model witness operator")


def witness(assertions, model):
    values = {name: encode(model.eval(term, model_completion=True)) for name, term in constants(assertions).items()}
    if not check_model(assertions, values):
        raise Unsupported("model witness did not validate")
    return values


def check_model(assertions, values):
    names = constants(assertions)
    if type(values) is not dict or values.keys() != names.keys():
        return False
    environment = {name: decode(term.sort(), values[name]) for name, term in names.items()}
    return all(evaluate(assertion, environment) is True for assertion in assertions)
