from .syntax import Problem


def normalize_faults(plan, span=None):
    widths = {"write": 1, "delay": 2, "partition": 4, "crash": 3}
    if type(plan) is not dict or plan.keys() - widths.keys():
        raise Problem("E_FAULT_PLAN", "Unknown fault plan or fault kind", span)
    result = {}
    for kind, entries in plan.items():
        if type(entries) is not list:
            raise Problem("E_FAULT_PLAN", f"{kind} faults must be an array", span)
        rows = []
        for entry in entries:
            row = [entry] if kind == "write" else entry
            if (type(row) is not list or len(row) != widths[kind]
                    or any(type(v) is not int or not 0 <= v < 2**32 for v in row)):
                raise Problem("E_FAULT_PLAN", f"Invalid {kind} fault entry", span)
            if kind in {"write", "delay"} and row[0] == 0:
                raise Problem("E_FAULT_PLAN", "Call numbers start at one", span)
            if kind in {"partition", "crash"} and not 1 <= row[-2] < row[-1]:
                raise Problem("E_FAULT_PLAN", "Fault intervals require 1 <= start < end", span)
            if kind == "partition":
                if row[0] == row[1]:
                    raise Problem("E_FAULT_PLAN", "Partition endpoints must differ", span)
                row = [*sorted(row[:2]), *row[2:]]
            rows.append(tuple(row))
        if len(set(rows)) != len(rows) or (kind == "delay" and len({row[0] for row in rows}) != len(rows)):
            raise Problem("E_FAULT_PLAN", f"Duplicate {kind} fault entry", span)
        if rows:
            result[kind] = [row[0] if kind == "write" else list(row) for row in sorted(rows)]
    return result


def scenario_faults(scenario):
    plan = {"write": list(scenario.failed_writes)}
    for kind, values in scenario.faults:
        entry = values[0] if kind == "write" and len(values) == 1 else list(values)
        plan.setdefault(kind, []).append(entry)
    return normalize_faults(plan, scenario.function.span)
