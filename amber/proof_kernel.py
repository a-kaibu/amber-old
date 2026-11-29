"""Certificate checking over Boolean combinations of integer linear inequalities."""

from math import gcd


class Unsupported(ValueError):
    pass


BRANCH_LIMIT = 128
ROW_LIMIT = 256


def add_rows(left, right, left_scale=1, right_scale=1):
    left_coefficients, left_bound = left
    right_coefficients, right_bound = right
    coefficients = {variable: factor * left_scale for variable, factor in left_coefficients}
    for variable, factor in right_coefficients:
        coefficients[variable] = coefficients.get(variable, 0) + factor * right_scale
    return (
        tuple(sorted((variable, factor) for variable, factor in coefficients.items() if factor)),
        left_bound * left_scale + right_bound * right_scale,
    )


def tighten(row):
    coefficients, bound = row
    divisor = gcd(*(factor for _, factor in coefficients))
    if divisor <= 1:
        return row
    return tuple((variable, factor // divisor) for variable, factor in coefficients), bound // divisor


def merge_branches(left, right):
    bounds = {}
    for coefficients, bound in left + right:
        opposite = tuple((variable, -factor) for variable, factor in coefficients)
        if opposite in bounds and bound + bounds[opposite] < 0:
            return None
        bounds[coefficients] = min(bound, bounds.get(coefficients, bound))
    return tuple(sorted(bounds.items()))


def branches(formula, positive=True):
    if type(formula) is bool:
        return [()] if formula == positive else []
    operator, *operands = formula
    if operator == "not":
        return branches(operands[0], not positive)
    if operator == "le":
        row = operands[0]
        if not positive:
            coefficients, bound = row
            row = tuple((variable, -factor) for variable, factor in coefficients), -bound - 1
        if not row[0]:
            return [()] if row[1] >= 0 else []
        return [(tighten(row),)]
    if operator not in {"and", "or"}:
        raise Unsupported(f"unsupported Boolean operator {operator}")
    conjunction = (operator == "and") == positive
    result = [()] if conjunction else []
    for operand in operands:
        term = branches(operand, positive)
        if conjunction:
            merged = {}
            for left in result:
                for right in term:
                    branch = merge_branches(left, right)
                    if branch is not None:
                        merged[branch] = None
                    if len(merged) > BRANCH_LIMIT:
                        raise Unsupported("too many Boolean branches")
            result = list(merged)
        else:
            result = list(dict.fromkeys(result + term))
        if len(result) > BRANCH_LIMIT or any(len(branch) > ROW_LIMIT for branch in result):
            raise Unsupported("certificate normalization limit exceeded")
    return result


def check_sat(rows_by_branch, variables, witness):
    if type(witness) is not dict or witness.keys() != variables.keys():
        return False
    for name, boolean in variables.items():
        value = witness[name]
        if type(value) is not int or (boolean and value not in (0, 1)):
            return False
    return any(
        all(sum(witness[variable] * factor for variable, factor in coefficients) <= bound
            for coefficients, bound in branch)
        for branch in rows_by_branch
    )


def check_unsat(rows_by_branch, certificate):
    if type(certificate) is not list or len(rows_by_branch) != len(certificate):
        return False
    for branch, combination in zip(rows_by_branch, certificate):
        if type(combination) is not list or not combination or len(combination) > len(branch):
            return False
        total = (), 0
        previous = -1
        for item in combination:
            if type(item) is not list or len(item) != 2:
                return False
            index, weight = item
            if (type(index) is not int or type(weight) is not int
                    or not previous < index < len(branch) or weight <= 0):
                return False
            previous = index
            total = add_rows(total, branch[index], right_scale=weight)
        coefficients, bound = total
        if coefficients or bound >= 0:
            return False
    return True
