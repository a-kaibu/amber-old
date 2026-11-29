import json
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

from .foreign import integer_bounds
from .project import BUILTINS, digest
from .syntax import Problem


BASE_IMPORTS = {
    "encoding/json": "json", "flag": "flag", "fmt": "fmt", "math/big": "big",
    "os": "os", "sort": "sort", "strconv": "strconv", "strings": "strings",
}


def string(value):
    return json.dumps(value)


def function_name(name):
    if "<" in name:
        return f"specialized_{digest(name)}"
    module, fn = name.split(".")
    return f"f{len(module)}_{module}_{fn}"


def decoder_name(kind):
    if "<" in kind:
        return f"decode_generic_{digest(kind)}"
    return f"decode_{function_name(kind)}"


def go_type(kind, project):
    if project.integer(kind):
        return "*big.Int"
    return "bool" if kind == "Bool" else "enumValue"


def compile_native(project, source, destination):
    compiler = shutil.which("go")
    if not compiler:
        raise Problem("E_GO_BUILD", "Go compiler is not available on PATH")
    destination = destination.resolve()
    destination.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(prefix=".amber-go-", dir=destination.parent) as temporary:
        path = Path(temporary)
        gofile = path / "program.go"
        artifact = path / "program.exe"
        gofile.write_text(source, encoding="utf-8")
        try:
            result = subprocess.run(
                [compiler, "build", "-o", str(artifact), str(gofile)], cwd=project.root,
                check=False, capture_output=True, encoding="utf-8", errors="replace", timeout=60,
            )
        except subprocess.TimeoutExpired as error:
            raise Problem("E_GO_BUILD", "Go compilation exceeded 60 seconds") from error
        if result.returncode != 0:
            raise Problem("E_GO_BUILD", "Go compiler rejected the generated program",
                          compiler_output=result.stderr.strip()[:8000])
        os.replace(artifact, destination)


class Emitter:
    def __init__(self, project):
        self.project = project
        packages = {sig.syntax.external.package for sig in project.declarations.values() if sig.syntax.external}
        self.imports = {**BASE_IMPORTS, **{
            package: f"external_{index}" for index, package in enumerate(sorted(packages - BASE_IMPORTS.keys()))
        }}

    def expression(self, node):
        kind, value, args = node.kind, node.value, node.args
        if kind == "int":
            return f"integer({string(str(value))})"
        if kind == "bool":
            return "true" if value else "false"
        if kind == "variant":
            values = ", ".join(self.expression(arg) for arg in args)
            return f"enumValue{{tag: {string(value)}, values: []any{{{values}}}}}"
        if kind == "name":
            return f"v_{value}"
        if kind in {"refine", "widen"}:
            return self.expression(args[0])
        if kind == "call":
            callee = value.replace(".", "_") if value in BUILTINS else function_name(value)
            arguments = "".join(f", {self.expression(arg)}" for arg in args)
            return f"{callee}(rt{arguments})"
        if kind == "if":
            condition, yes, no = map(self.expression, args)
            return f"(func() {go_type(node.type, self.project)} {{ if {condition} {{ return {yes} }}; return {no} }})()"
        if kind == "match":
            subject = self.expression(args[0])
            variants = self.project.enums[args[0].type]
            cases = []
            for tag, names, arm in args[1]:
                bindings = " ".join(
                    f"v_{name} := subject.values[{index}].({go_type(field, self.project)}); _ = v_{name};"
                    for index, (name, field) in enumerate(zip(names, variants[tag]))
                )
                cases.append(f"case {string(tag)}: {bindings} return {self.expression(arm)};")
            return (f"(func() {go_type(node.type, self.project)} {{ subject := {subject}; switch subject.tag "
                    f"{{ {' '.join(cases)} }};"
                    ' panic("invalid enum value") })()')
        if kind == "parallel":
            return self.parallel_expression(args)
        if kind == "at":
            values, index = map(self.expression, args)
            output = go_type(node.type, self.project)
            return (f"(func() {output} {{ vector := {values}; index := {index};"
                    f" return vector.values[index.Int64()].({output}) }})()")
        if kind == "concat":
            left, right = map(self.expression, args)
            element = go_type(node.value, self.project)
            fields = ", ".join(
                f"{name}.values[{position}].({element})"
                for name, arg in zip(("left", "right"), args)
                for position in range(self.project.vectors[arg.type][1])
            )
            return (f'(func() enumValue {{ left := {left}; _ = left; right := {right}; _ = right;'
                    f' return enumValue{{tag: "Items", values: []any{{{fields}}}}} }})()')
        left = self.expression(args[0])
        if kind == "unary":
            return f"new(big.Int).Neg({left})" if value == "-" else f"(!{left})"
        right = self.expression(args[1])
        if value in {"+", "-", "*"}:
            method = {"+": "Add", "-": "Sub", "*": "Mul"}[value]
            return f"new(big.Int).{method}({left}, {right})"
        if self.project.integer(args[0].type):
            return f"({left}.Cmp({right}) {value} 0)"
        if args[0].type in self.project.enums:
            negate = "!" if value == "!=" else ""
            return f"({negate}equalValue({left}, {right}))"
        return f"({left} {value} {right})"

    def parallel_expression(self, blocks):
        lanes = []
        for index, (bindings, result) in enumerate(blocks):
            locals_ = " ".join(
                f"var v_{name} {go_type(expr.type, self.project)};" for name, expr in bindings
            )
            steps = [
                f"func() {{ v_{name} = {self.expression(expr)}; _ = v_{name} }}" for name, expr in bindings
            ]
            steps.append(f"func() {{ output[{index}] = {self.expression(result)} }}")
            lanes.append(f"(func() []func() {{ {locals_} return []func(){{{', '.join(steps)}}} }})()")
        return (f'(func() enumValue {{ output := make([]any, 2); rt.parallel([2][]func(){{{", ".join(lanes)}}});'
                ' return enumValue{tag: "Both", values: output} })()')

    def function(self, impl):
        sig = impl.signature
        params = "".join(f", v_{name} {go_type(kind, self.project)}" for name, kind in sig.params)
        lines = [f"func {function_name(sig.name)}(rt *simulation{params}) {go_type(sig.returns, self.project)} {{"]
        if sig.syntax.external:
            return "\n".join([*lines, *self.external_body(impl), "}"])
        for name, expr in impl.bindings:
            lines.extend((f"v_{name} := {self.expression(expr)}", f"_ = v_{name}"))
        lines.extend((f"return {self.expression(impl.result)}", "}"))
        return "\n".join(lines)

    def external_body(self, impl):
        sig = impl.signature
        external = sig.syntax.external
        imported = f"{self.imports[external.package]}.{external.symbol}"
        expected = f"func({', '.join(external.inputs)}) {external.output}"
        lines = [f"var host {expected} = {imported}"]
        arguments = []
        for (name, _), abi in zip(sig.params, external.inputs):
            value = f"v_{name}"
            if abi == "bool":
                arguments.append(value)
                continue
            minimum, maximum = integer_bounds(abi, input_position=True)
            invalid = f'{value}.Cmp(integer("{minimum}")) < 0 || {value}.Cmp(integer("{maximum}")) > 0'
            message = string(f"Foreign ABI range violation in {sig.name} for {name}")
            lines.append(f"if {invalid} {{ fail({message}) }}")
            scalar = f"{value}.Uint64()" if abi == "uint64" else f"{value}.Int64()"
            arguments.append(f"int({scalar})" if abi == "int" else scalar)
        lines.append(f"hostResult := host({', '.join(arguments)})")
        result = {
            "bool": "hostResult", "uint64": "new(big.Int).SetUint64(hostResult)",
            "int": "big.NewInt(int64(hostResult))", "int64": "big.NewInt(hostResult)",
        }[external.output]
        lines.append(f"v_result := {result}")
        if external.mode == "checked":
            predicate = self.project.refinements.get(sig.returns)
            if predicate is not None:
                message = string(f"Foreign refinement violation in {sig.name}")
                lines.append(f"{{ v_self := v_result; _ = v_self; if !({self.expression(predicate)}) {{ fail({message}) }} }}")
            for clause in impl.ensures:
                message = string(f"Foreign postcondition violation in {sig.name}")
                lines.append(f"if !({self.expression(clause)}) {{ fail({message}) }}")
        values = "".join(f", v_{name}" for name, _ in sig.params)
        lines.extend((
            f"rt.record({string(sig.name)}, v_result{values})",
            "return v_result",
        ))
        return lines

    def dispatch(self, impl):
        sig = impl.signature
        lines = [f"case {string(sig.name)}:", f'if len(args) != {len(sig.params)} {{ fail("wrong argument count") }}']
        for index, (name, kind) in enumerate(sig.params):
            argument = f"args[{index}]"
            lines.append(f"v_{name} := {self.decode(kind, argument, False)}")
        for clause in impl.requires:
            message = string(f"input violates precondition of {sig.name}")
            lines.append(f"if !({self.expression(clause)}) {{ fail({message}) }}")
        arguments = "".join(f", v_{name}" for name, _ in sig.params)
        lines.append(f"return {function_name(sig.name)}(rt{arguments})")
        return "\n".join(lines)

    def decode(self, kind, text, encoded):
        if kind == "Int":
            return f"integer({text})"
        if kind == "Bool":
            return f"boolean({text})"
        decoder = decoder_name(kind)
        if kind in self.project.enums:
            return f"{decoder}({text}, {str(encoded).lower()})"
        return f"{decoder}({text})"

    def decoder(self, kind):
        name = decoder_name(kind)
        if kind in self.project.refinements:
            predicate = self.expression(self.project.refinements[kind])
            return (f"func {name}(text string) *big.Int {{ v_self := integer(text); "
                    f"if !({predicate}) {{ fail({string(f'invalid argument for {kind}')}) }}; return v_self }}")
        lines = [f"func {name}(text string, encoded bool) enumValue {{",
                 "tag, raw := enumInput(text, encoded)", "switch tag {"]
        for tag, fields in self.project.enums[kind].items():
            check = f"len(raw) != {len(fields)}" + (" || raw != nil" if not fields else "")
            lines.extend((f"case {string(tag)}:",
                          f'if {check} {{ fail("invalid enum payload") }}'))
            arguments = ", ".join(self.decode(field, f"strings.TrimSpace(string(raw[{i}]))", True)
                                  for i, field in enumerate(fields))
            lines.append(f"return enumValue{{tag: tag, values: []any{{{arguments}}}}}")
        lines.extend(("}", 'fail("invalid enum variant: " + tag)', "return enumValue{}", "}"))
        return "\n".join(lines)

    def source(self):
        executable = [name for name in self.project.order if self.project.functions[name].executable]
        functions = [self.function(self.project.implementations[name]) for name in executable]
        cases = [
            self.dispatch(self.project.implementations[name]) for name in sorted(executable)
            if self.project.entrypoint(self.project.functions[name])
        ]
        dispatcher = "\n".join(["func invoke(rt *simulation, name string, args []string) any {",
                                "switch name {", *cases, "}", 'fail("unknown entry function")', "return nil", "}"])
        kinds = sorted(self.project.enums.keys() | self.project.refinements.keys())
        decoders = [self.decoder(kind) for kind in kinds if "@" not in kind and not self.project.linear(kind)]
        imports = "\n".join(
            f"    {alias} {string(path)}" for path, alias in sorted(self.imports.items())
        )
        return "\n\n".join([HEADER.replace("__AMBER_IMPORTS__", imports), *decoders, *functions, dispatcher]) + "\n"


HEADER = """// Code generated by Amber. DO NOT EDIT.
package main

import (
__AMBER_IMPORTS__
)

type enumValue struct {
    tag string
    values []any
}

func (value enumValue) MarshalJSON() ([]byte, error) {
    if len(value.values) == 0 { return json.Marshal(value.tag) }
    return json.Marshal(map[string]any{"tag": value.tag, "values": value.values})
}

func equalValue(left, right any) bool {
    switch value := left.(type) {
    case *big.Int:
        return value.Cmp(right.(*big.Int)) == 0
    case bool:
        return value == right.(bool)
    case enumValue:
        other := right.(enumValue)
        if value.tag != other.tag || len(value.values) != len(other.values) { return false }
        for index, field := range value.values {
            if !equalValue(field, other.values[index]) { return false }
        }
        return true
    }
    panic("unrecognized enum value")
}

type event struct {
    Call string `json:"call"`
    Value any `json:"value"`
    Arguments *[]any `json:"arguments,omitempty"`
}

type simulation struct {
    state uint32
    schedule uint32
    groupCount uint64
    time *big.Int
    storage map[string]*big.Int
    failWrites map[uint64]bool
    writes uint64
    trace []event
    nodes distributed
}

func (rt *simulation) record(call string, value any, arguments ...any) {
    if arguments == nil { arguments = []any{} }
    rt.trace = append(rt.trace, event{Call: call, Value: value, Arguments: &arguments})
}

func randomStep(state uint32) uint32 {
    return 1664525*state + 1013904223
}

func sim_now(rt *simulation) *big.Int {
    value := rt.time
    rt.time = new(big.Int).Add(value, big.NewInt(1))
    rt.trace = append(rt.trace, event{Call: "sim.now", Value: value})
    return value
}

func sim_roll(rt *simulation) *big.Int {
    rt.state = randomStep(rt.state)
    value := big.NewInt(int64(rt.state % 100))
    rt.trace = append(rt.trace, event{Call: "sim.roll", Value: value})
    return value
}

func sim_load(rt *simulation, key *big.Int) *big.Int {
    value, found := rt.storage[key.String()]
    if !found { value = big.NewInt(0) }
    rt.record("sim.load", value, key)
    return value
}

func sim_save(rt *simulation, key, value *big.Int) bool {
    rt.writes++
    ok := !rt.failWrites[rt.writes]
    if ok { rt.storage[key.String()] = value }
    rt.record("sim.save", ok, key, value)
    return ok
}

type message struct {
    from, to string
    value *big.Int
    ready uint64
}

type distributed struct {
    tick, sent uint64
    offline map[uint64]bool
    local map[string]map[string]*big.Int
    pending []message
    partitions, crashes [][]uint64
    delays map[uint64]uint64
}

func advance(rt *simulation) {
    net := &rt.nodes
    net.tick++
    offline := make(map[uint64]bool)
    for _, row := range net.crashes {
        if row[1] <= net.tick && net.tick < row[2] { offline[row[0]] = true }
    }
    stops, restarts := []uint64{}, []uint64{}
    for node := range offline {
        if !net.offline[node] { stops = append(stops, node) }
    }
    for node := range net.offline {
        if !offline[node] { restarts = append(restarts, node) }
    }
    sort.Slice(stops, func(i, j int) bool { return stops[i] < stops[j] })
    sort.Slice(restarts, func(i, j int) bool { return restarts[i] < restarts[j] })
    for _, node := range stops {
        key := strconv.FormatUint(node, 10)
        delete(net.local, key)
        kept := net.pending[:0]
        for _, packet := range net.pending {
            if packet.to != key { kept = append(kept, packet) }
        }
        net.pending = kept
        rt.record("sim.crash", false, node, net.tick)
    }
    for _, node := range restarts {
        rt.record("sim.restart", true, node, net.tick)
    }
    net.offline = offline
}

func (net *distributed) alive(node *big.Int) bool {
    return !node.IsUint64() || !net.offline[node.Uint64()]
}

func (net *distributed) connected(from, to string) bool {
    for _, row := range net.partitions {
        if row[2] > net.tick || net.tick >= row[3] { continue }
        first, second := strconv.FormatUint(row[0], 10), strconv.FormatUint(row[1], 10)
        if (from == first && to == second) || (from == second && to == first) { return false }
    }
    return true
}

func sim_send(rt *simulation, from, to, value *big.Int) bool {
    advance(rt)
    net := &rt.nodes
    net.sent++
    sent := net.alive(from) && net.alive(to) && net.connected(from.String(), to.String())
    if sent {
        net.pending = append(net.pending, message{from.String(), to.String(), value, net.tick + net.delays[net.sent]})
    }
    rt.record("sim.send", sent, from, to, value)
    return sent
}

func optionalInt(value *big.Int) enumValue {
    if value == nil { return enumValue{tag: "None"} }
    return enumValue{tag: "Some", values: []any{value}}
}

func sim_receive(rt *simulation, to *big.Int) enumValue {
    advance(rt)
    net := &rt.nodes
    var value *big.Int
    if net.alive(to) {
        key := to.String()
        for index, packet := range net.pending {
            if packet.to == key && packet.ready <= net.tick && net.connected(packet.from, key) {
                value = packet.value
                net.pending = append(net.pending[:index], net.pending[index+1:]...)
                break
            }
        }
    }
    result := optionalInt(value)
    rt.record("sim.receive", result, to)
    return result
}

func sim_alive(rt *simulation, node *big.Int) bool {
    advance(rt)
    result := rt.nodes.alive(node)
    rt.record("sim.alive", result, node)
    return result
}

func sim_get_local(rt *simulation, node, key *big.Int) enumValue {
    advance(rt)
    result := optionalInt(rt.nodes.local[node.String()][key.String()])
    rt.record("sim.get_local", result, node, key)
    return result
}

func sim_put_local(rt *simulation, node, key, value *big.Int) bool {
    advance(rt)
    allowed := rt.nodes.alive(node)
    if allowed {
        address := node.String()
        if rt.nodes.local[address] == nil { rt.nodes.local[address] = make(map[string]*big.Int) }
        rt.nodes.local[address][key.String()] = value
    }
    rt.record("sim.put_local", allowed, node, key, value)
    return allowed
}

func (rt *simulation) parallel(lanes [2][]func()) {
    group := rt.groupCount
    rt.groupCount++
    var indices [2]int
    for {
        ready := make([]int, 0, 2)
        for lane, steps := range lanes {
            if indices[lane] < len(steps) { ready = append(ready, lane) }
        }
        if len(ready) == 0 { return }
        rt.schedule = randomStep(rt.schedule)
        lane := ready[int(rt.schedule >> 16) % len(ready)]
        step := indices[lane]
        rt.record("sim.schedule", lane, group, step)
        indices[lane]++
        lanes[lane][step]()
    }
}

func writeFaults(spec string) (map[uint64]bool, []uint64) {
    set := make(map[uint64]bool)
    ordered := make([]uint64, 0)
    if spec != "" {
        for _, token := range strings.Split(spec, ",") {
            call, err := strconv.ParseUint(token, 10, 32)
            if err != nil || call == 0 || set[call] { fail("invalid or duplicate write fault index") }
            set[call] = true
            ordered = append(ordered, call)
        }
        sort.Slice(ordered, func(i, j int) bool { return ordered[i] < ordered[j] })
    }
    return set, ordered
}

func parseFaults(spec string) map[string][][]uint64 {
    plan := make(map[string][][]uint64)
    var object map[string]json.RawMessage
    if json.Unmarshal([]byte(spec), &object) != nil || object == nil { fail("invalid fault plan") }
    widths := map[string]int{"write": 1, "delay": 2, "partition": 4, "crash": 3}
    for kind, raw := range object {
        var entries []json.RawMessage
        width := widths[kind]
        if width == 0 || json.Unmarshal(raw, &entries) != nil || entries == nil { fail("invalid fault kind or list") }
        for _, entry := range entries {
            fields := []json.RawMessage{entry}
            if kind != "write" && json.Unmarshal(entry, &fields) != nil { fail("invalid fault entry") }
            if len(fields) != width { fail("invalid fault entry width") }
            row := make([]uint64, width)
            for index, field := range fields {
                value, error := strconv.ParseUint(strings.TrimSpace(string(field)), 10, 32)
                if error != nil { fail("invalid fault integer") }
                row[index] = value
            }
            if (kind == "write" || kind == "delay") && row[0] == 0 { fail("fault call index must be positive") }
            if (kind == "crash" || kind == "partition") && (row[width-2] == 0 || row[width-2] >= row[width-1]) {
                fail("invalid fault interval")
            }
            if kind == "partition" {
                if row[0] == row[1] { fail("partition endpoints must differ") }
                if row[0] > row[1] { row[0], row[1] = row[1], row[0] }
            }
            plan[kind] = append(plan[kind], row)
        }
        rows := plan[kind]
        sort.Slice(rows, func(i, j int) bool {
            for col := 0; col < width; col++ {
                if rows[i][col] != rows[j][col] { return rows[i][col] < rows[j][col] }
            }
            return false
        })
        for i := 1; i < len(rows); i++ {
            equal := true
            for col := 0; col < width; col++ { equal = equal && rows[i-1][col] == rows[i][col] }
            if equal || (kind == "delay" && rows[i-1][0] == rows[i][0]) { fail("duplicate fault entry") }
        }
    }
    return plan
}

func fail(message string) {
    fmt.Fprintln(os.Stderr, message)
    os.Exit(1)
}

func integer(text string) *big.Int {
    value, ok := new(big.Int).SetString(text, 10)
    if !ok { fail("invalid integer: " + text) }
    return value
}

func boolean(text string) bool {
    switch text {
    case "true": return true
    case "false": return false
    default: fail("invalid Bool: " + text); return false
    }
}

func enumInput(text string, encoded bool) (string, []json.RawMessage) {
    if strings.HasPrefix(strings.TrimSpace(text), "{") {
        var object map[string]json.RawMessage
        var tag string
        var values []json.RawMessage
        if json.Unmarshal([]byte(text), &object) != nil || len(object) != 2 ||
            json.Unmarshal(object["tag"], &tag) != nil ||
            json.Unmarshal(object["values"], &values) != nil || values == nil {
            fail("invalid enum object")
        }
        return tag, values
    }
    if encoded {
        var tag string
        if json.Unmarshal([]byte(text), &tag) != nil { fail("invalid enum tag") }
        return tag, nil
    }
    return text, nil
}

func main() {
    seed := flag.Uint64("seed", 1, "simulation seed")
    faultSpec := flag.String("fail-writes", "", "comma-separated failed write call indices")
    worldSpec := flag.String("faults", "", "JSON plan for storage and distributed faults")
    flag.Parse()
    if *seed > 4294967295 { fail("seed must be an unsigned 32-bit integer") }
    if flag.NArg() == 0 { fail("usage: program [-seed N] module.function [arguments...]") }
    failures, ordered := writeFaults(*faultSpec)
    plan := make(map[string][][]uint64)
    if *worldSpec != "" {
        if *faultSpec != "" { fail("specify one fault plan") }
        plan = parseFaults(*worldSpec)
        for _, row := range plan["write"] { failures[row[0]] = true; ordered = append(ordered, row[0]) }
    }
    delays := make(map[uint64]uint64)
    for _, row := range plan["delay"] { delays[row[0]] = row[1] }
    rt := &simulation{
        state: uint32(*seed), schedule: uint32(*seed) ^ 0x9e3779b9, time: big.NewInt(1700000000),
        storage: make(map[string]*big.Int), failWrites: failures, trace: make([]event, 0),
        nodes: distributed{local: make(map[string]map[string]*big.Int),
            partitions: plan["partition"], crashes: plan["crash"], delays: delays},
    }
    result := invoke(rt, flag.Arg(0), flag.Args()[1:])
    output := map[string]any{"result": result, "seed": *seed, "trace": rt.trace}
    faults := make(map[string]any)
    for kind, rows := range plan { if kind != "write" && len(rows) != 0 { faults[kind] = rows } }
    if len(ordered) != 0 { faults["write"] = ordered }
    if len(faults) != 0 { output["faults"] = faults }
    if err := json.NewEncoder(os.Stdout).Encode(output); err != nil { fail(err.Error()) }
}"""
