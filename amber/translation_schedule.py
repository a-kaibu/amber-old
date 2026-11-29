import z3

from .translation_enums import UnsupportedTranslation


def explore(trace, lengths, scopes, path, step, join, select):
    """Symbolically run each possible cooperative schedule for a two-lane group."""
    group = trace.new_group(path)
    remaining = 1200

    def visit(indices, states, guard):
        nonlocal remaining
        remaining -= 1
        if remaining < 0:
            raise UnsupportedTranslation("parallel interleaving expansion limit exceeded")
        ready = [lane for lane in (0, 1) if indices[lane] < lengths[lane]]
        if not ready:
            return join(states)

        def run(lane, condition):
            cursor = indices[lane]
            trace.record("sim.schedule", (group, z3.IntVal(cursor), z3.IntVal(lane)), condition)
            scopes = list(states)
            scopes[lane] = step(lane, cursor, states[lane], condition)
            next_indices = list(indices)
            next_indices[lane] += 1
            return visit(next_indices, scopes, condition)

        if len(ready) == 1:
            return run(ready[0], guard)
        choice = trace.choose(group, *indices)
        left = run(0, z3.And(guard, choice))
        right = run(1, z3.And(guard, z3.Not(choice)))
        return select(choice, left, right)

    return visit([0, 0], scopes, path)
