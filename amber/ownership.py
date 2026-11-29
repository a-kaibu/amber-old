from .syntax import Problem


class Ownership:
    """Check exactly-once consumption of the linear values in a typed function body."""

    def __init__(self, project):
        self.project = project

    def owned(self, bindings):
        return {name for name, kind in bindings if self.project.linear(kind)}

    def verify(self, implementation):
        if implementation.result is None:
            return
        signature = implementation.signature
        available = self.owned(signature.params)
        self.block(implementation.bindings, implementation.result, available)
        self.must_consume(available, signature.syntax.span)

    def must_consume(self, names, span):
        if names:
            raise Problem("E_LINEAR_UNUSED", "Linear values must be consumed or returned", span, values=sorted(names))

    def block(self, bindings, result, available):
        locals_ = set()
        for name, value in bindings:
            self.expression(value, available)
            if self.project.linear(value.type):
                available.add(name)
                locals_.add(name)
        self.expression(result, available)
        self.must_consume(available & locals_, result.span)

    def expression(self, node, available):
        kind, value, args = node.kind, node.value, node.args
        if kind == "name" and self.project.linear(node.type):
            if value not in available:
                raise Problem("E_LINEAR_USED", f"Linear value {value} is already consumed", node.span, value=value)
            available.remove(value)
        elif kind == "if":
            self.expression(args[0], available)
            sides = [self.branch(branch, available) for branch in args[1:]]
            self.join(available, sides, node.span)
        elif kind == "match":
            subject, arms = args
            self.expression(subject, available)
            remaining = []
            for tag, names, arm in arms:
                local = self.owned(zip(names, self.project.enums[subject.type][tag]))
                side = self.branch(arm, available | local)
                self.must_consume(side & local, arm.span)
                remaining.append(side)
            self.join(available, remaining, node.span)
        elif kind == "parallel":
            consumed = []
            for bindings, result in args:
                side = available.copy()
                self.block(bindings, result, side)
                consumed.append(available - side)
            overlap = consumed[0] & consumed[1]
            if overlap:
                raise Problem("E_LINEAR_PARALLEL", "Both parallel lanes consume the same linear values",
                              node.span, values=sorted(overlap))
            available.difference_update(*consumed)
        elif kind == "binary" and value in {"&&", "||"}:
            self.expression(args[0], available)
            self.join(available, [available, self.branch(args[1], available)], node.span)
        elif kind == "binary" and value in {"==", "!="} and self.project.linear(args[0].type):
            raise Problem("E_LINEAR_COMPARE", "Executable comparison cannot consume linear values", node.span)
        else:
            for argument in args:
                self.expression(argument, available)

    def branch(self, expression, available):
        remaining = available.copy()
        self.expression(expression, remaining)
        return remaining

    def join(self, available, remaining, span):
        first = remaining[0]
        for other in remaining[1:]:
            if first != other:
                raise Problem("E_LINEAR_BRANCH", "Branches consume different linear values", span,
                              values=sorted(first ^ other))
        available.intersection_update(first)
