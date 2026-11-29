import z3

from .proof_kernel import Unsupported
from .proof_models import constants


def partition(assertions):
    pending = list(reversed(assertions))
    context = []
    quantifier = None
    while pending:
        formula = pending.pop()
        if z3.is_and(formula):
            pending.extend(reversed(formula.children()))
        elif z3.is_not(formula) and z3.is_quantifier(formula.arg(0)):
            witness = formula.arg(0)
            if quantifier is not None or not witness.is_exists() or witness.num_vars() != 1:
                raise Unsupported("unsupported quantified witness form")
            quantifier = witness
        else:
            context.append(formula)
    if quantifier is None:
        raise Unsupported("no existential witness in the obligation")
    return context, quantifier


def instances(assertions, choices):
    if type(choices) is not list or not 1 <= len(choices) <= 16:
        raise Unsupported("invalid existential witness list")
    context, quantifier = partition(assertions)
    sort = quantifier.var_sort(0)
    declarations = constants([*context, quantifier.body()])
    for choice in choices:
        kind = sort.kind()
        if type(choice) is bool and kind == z3.Z3_BOOL_SORT:
            argument = z3.BoolVal(choice, ctx=sort.ctx)
        elif type(choice) is int and kind == z3.Z3_INT_SORT:
            argument = z3.IntVal(choice, ctx=sort.ctx)
        elif (type(choice) is dict and choice.keys() == {"input"} and type(choice["input"]) is str
              and choice["input"] in declarations and declarations[choice["input"]].sort() == sort):
            argument = declarations[choice["input"]]
        else:
            raise Unsupported("existential witness has the wrong sort")
        context.append(z3.Not(z3.substitute_vars(quantifier.body(), argument)))
    return context


def candidate_groups(assertions):
    context, quantifier = partition(assertions)
    sort = quantifier.var_sort(0)
    body = quantifier.body()
    references = [{"input": name} for name, term in sorted(constants([*context, body]).items())
                  if term.sort() == sort]
    if sort.kind() == z3.Z3_BOOL_SORT:
        literals = [False, True]
    elif sort.kind() == z3.Z3_INT_SORT:
        numbers = {0: None, 1: None, -1: None}
        pending = [body]
        seen = set()
        while pending:
            term = pending.pop()
            if term in seen:
                continue
            seen.add(term)
            if z3.is_int_value(term):
                number = term.as_long()
                for value in (number, number + 1, number - 1):
                    numbers.setdefault(value, None)
            elif z3.is_app(term):
                pending.extend(reversed(term.children()))
        literals = list(numbers)[:12]
    else:
        raise Unsupported("unsupported existential witness sort")
    for candidate in (references + literals)[:16]:
        yield [candidate]
    for size in range(2, min(len(literals), 12) + 1):
        yield literals[:size]
    combined = (literals[:8] + references)[:16]
    if len(combined) > len(literals[:8]):
        yield combined
