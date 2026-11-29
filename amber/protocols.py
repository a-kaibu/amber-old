from collections import deque
from dataclasses import dataclass

from .syntax import Problem


@dataclass(frozen=True)
class Role:
    source: str | None
    target: str | None


class Protocols:
    """Validate the exposed linear transitions and exhaustively check their finite graph."""

    def __init__(self, project):
        self.project = project
        self.declarations = {}
        self.states = {}
        self.actions = {}
        self.reports = {}
        for module in project.modules.values():
            for protocol in module.protocols:
                self.register(module.name, protocol)
        self.check_signatures()

    def register(self, module, protocol):
        name = f"{module}.{protocol.name}"
        if name in self.declarations or not protocol.states or len(set(protocol.states)) != len(protocol.states):
            raise Problem("E_PROTOCOL_SHAPE", "Protocol names and states must be unique", protocol.span)
        states = set(protocol.states)
        terminals, forbidden = set(protocol.terminals), set(protocol.forbidden)
        if (protocol.initial not in states or not terminals or not terminals <= states or not forbidden <= states
                or len(terminals) != len(protocol.terminals) or len(forbidden) != len(protocol.forbidden)):
            raise Problem("E_PROTOCOL_SHAPE", "Invalid initial, terminal, or forbidden states", protocol.span)
        self.declarations[name] = protocol
        for state in protocol.states:
            kind = f"{module}.{state}"
            declaration = self.project.types.get(kind)
            if declaration is None or not declaration.linear or declaration.parameters or kind in self.states:
                raise Problem("E_PROTOCOL_SHAPE", f"State {kind} must be a unique local, non-generic linear enum",
                              protocol.span)
            self.states[kind] = name
        outgoing = {state: [] for state in protocol.states}
        self.action(module, protocol.start, Role(None, protocol.initial), protocol.span)
        for edge in protocol.transitions:
            if edge.source not in states or edge.target not in states or edge.source in terminals:
                raise Problem("E_PROTOCOL_SHAPE", "Transitions require known states and a nonterminal source", edge.span)
            outgoing[edge.source].append(edge)
            self.action(module, edge.action, Role(edge.source, edge.target), edge.span)
        exits = {state for _, state in protocol.finishes}
        if exits != terminals:
            raise Problem("E_PROTOCOL_SHAPE", "Exactly the terminal states need finish operations", protocol.span)
        for action, state in protocol.finishes:
            self.action(module, action, Role(state, None), protocol.span)
        self.reports[name] = check_graph(protocol, outgoing, module)

    def action(self, module, action, role, span):
        name = f"{module}.{action}"
        if name in self.actions:
            raise Problem("E_PROTOCOL_ACTION", f"Action {name} is already declared", span)
        signature = self.project.declarations.get(name)
        if (signature is None or signature.syntax.parameters or signature.syntax.external
                or name in self.project.scenarios or name in self.project.properties):
            raise Problem("E_PROTOCOL_ACTION", f"{name} needs an ordinary local function", span)
        self.actions[name] = Role(
            f"{module}.{role.source}" if role.source else None,
            f"{module}.{role.target}" if role.target else None,
        )

    def nested_states(self, kind):
        pending, seen, found = [kind], set(), set()
        while pending:
            item = pending.pop()
            if item in seen:
                continue
            seen.add(item)
            if item in self.states:
                found.add(item)
            for fields in self.project.enums.get(item, {}).values():
                pending.extend(fields)
        return found

    def check_signatures(self):
        for kind in self.states:
            if any(self.nested_states(field) for fields in self.project.enums[kind].values() for field in fields):
                raise Problem("E_PROTOCOL_SHAPE", f"State {kind} cannot contain another protocol state",
                              self.project.types[kind].span)
        for name, role in self.actions.items():
            signature = self.project.declarations[name]
            parameters = [kind for _, kind in signature.params]
            if role.source and (not parameters or parameters.pop(0) != role.source):
                raise Problem("E_PROTOCOL_ACTION", f"{name} must consume {role.source} as its first argument",
                              signature.syntax.span)
            if role.target and signature.returns != role.target:
                raise Problem("E_PROTOCOL_ACTION", f"{name} must return {role.target}", signature.syntax.span)
            extra = parameters + ([signature.returns] if role.target is None else [])
            if any(self.nested_states(kind) for kind in extra):
                raise Problem("E_PROTOCOL_ACTION", f"{name} transfers extra protocol states", signature.syntax.span)

    def check_access(self, function, kind, operation, span):
        if kind not in self.states:
            return
        role = self.actions.get(function)
        allowed = role is not None and kind == (role.target if operation == "construct" else role.source)
        if not allowed:
            raise Problem("E_PROTOCOL_ACTION", f"{function} cannot {operation} protocol state {kind}", span)

    def availability(self, name):
        protocol = self.declarations[name]
        module = name.split(".")[0]
        for state in self.reports[name]["reachable"]:
            selected = [edge.action for edge in protocol.transitions if edge.source == state]
            selected.extend(action for action, origin in protocol.finishes if origin == state)
            yield f"{module}.{state}", [f"{module}.{action}" for action in selected]


def check_graph(protocol, outgoing, module):
    span = protocol.span
    initial = protocol.initial
    terminals, forbidden = set(protocol.terminals), set(protocol.forbidden)
    reachable = {initial: None}
    pending = deque([initial])

    def step(edge):
        return {"from": edge.source, "action": f"{module}.{edge.action}", "to": edge.target}

    def prefix(state):
        path = []
        while reachable[state] is not None:
            edge = reachable[state]
            path.append(step(edge))
            state = edge.source
        return list(reversed(path))

    while pending:
        state = pending.popleft()
        if state in forbidden:
            raise Problem("E_PROTOCOL_SAFETY", f"Protocol can reach forbidden state {state}", span,
                          state=state, trace=prefix(state))
        if state not in terminals and not outgoing[state]:
            raise Problem("E_PROTOCOL_DEADLOCK", f"Protocol can stall at nonterminal state {state}", span,
                          state=state, trace=prefix(state))
        for edge in outgoing[state]:
            if edge.target not in reachable:
                reachable[edge.target] = edge
                pending.append(edge.target)

    # A reachable directed cycle is precisely an infinite trace in this finite model.
    visiting = {initial: 0}
    visited = set()
    path = []
    stack = [(initial, iter(outgoing[initial]))]
    while stack:
        state, edges = stack[-1]
        edge = next(edges, None)
        if edge is None:
            stack.pop()
            visiting.pop(state)
            visited.add(state)
            if path:
                path.pop()
            continue
        if edge.target in visiting:
            cycle = [step(item) for item in (*path[visiting[edge.target]:], edge)]
            raise Problem("E_PROTOCOL_LIVENESS", f"Protocol has an infinite path through {edge.target}", span,
                          state=edge.target, trace=prefix(edge.target), cycle=cycle)
        if edge.target not in visited:
            path.append(edge)
            visiting[edge.target] = len(path)
            stack.append((edge.target, iter(outgoing[edge.target])))
    return {
        "initial": initial,
        "start": f"{module}.{protocol.start}",
        "reachable": sorted(reachable),
        "terminals": sorted(terminals & reachable.keys()),
        "forbidden": sorted(forbidden),
        "transitions": [step(edge) for edge in protocol.transitions],
        "finishes": {f"{module}.{action}": state for action, state in protocol.finishes},
    }
