from dataclasses import dataclass


def some(value):
    return {"tag": "Some", "values": [value]}


@dataclass(frozen=True)
class Message:
    sender: int
    recipient: int
    value: int
    ready: int


class Nodes:
    def __init__(self, faults, trace):
        self.trace = trace
        self.partitions = faults.get("partition", ())
        self.crashes = faults.get("crash", ())
        self.delays = dict(faults.get("delay", ()))
        self.tick = 0
        self.send_count = 0
        self.offline = set()
        self.local = {}
        self.in_flight = []

    def advance(self):
        self.tick += 1
        offline = {node for node, start, end in self.crashes if start <= self.tick < end}
        stopped, restarted = offline - self.offline, self.offline - offline
        self.offline = offline
        for node in sorted(stopped):
            self.local.pop(node, None)
            self.trace.append({"call": "sim.crash", "arguments": [node, self.tick], "value": False})
        if stopped:
            self.in_flight = [message for message in self.in_flight if message.recipient not in stopped]
        for node in sorted(restarted):
            self.trace.append({"call": "sim.restart", "arguments": [node, self.tick], "value": True})

    def connected(self, left, right):
        left, right = sorted((left, right))
        return not any(source == left and target == right and start <= self.tick < end
                       for source, target, start, end in self.partitions)

    def send(self, sender, recipient, value):
        self.send_count += 1
        if sender in self.offline or recipient in self.offline or not self.connected(sender, recipient):
            return False
        ready = self.tick + self.delays.get(self.send_count, 0)
        self.in_flight.append(Message(sender, recipient, value, ready))
        return True

    def receive(self, recipient):
        if recipient in self.offline:
            return "None"
        for index, message in enumerate(self.in_flight):
            if (message.recipient == recipient and message.ready <= self.tick
                    and self.connected(message.sender, recipient)):
                self.in_flight.pop(index)
                return some(message.value)
        return "None"

    def perform(self, name, arguments):
        self.advance()
        node = arguments[0]
        match name:
            case "sim.send":
                return self.send(*arguments)
            case "sim.receive":
                return self.receive(node)
            case "sim.alive":
                return node not in self.offline
            case "sim.get_local":
                values = self.local.get(node, {})
                key = arguments[1]
                return some(values[key]) if key in values else "None"
            case "sim.put_local":
                if node in self.offline:
                    return False
                self.local.setdefault(node, {})[arguments[1]] = arguments[2]
                return True
        raise AssertionError(name)
