package main

import (
	"encoding/json"
	"os/exec"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
)

func testDistributed(t *testing.T, root, compiler string, invoke func(*testing.T, string, ...string)) {
	execute := func(t *testing.T, executable string, args ...string) string {
		t.Helper()
		cmd := exec.Command(executable, args...)
		cmd.Dir = root
		out, err := cmd.CombinedOutput()
		if err != nil {
			t.Fatalf("%s %v returned %v\n%s", executable, args, err, out)
		}
		return strings.TrimSpace(string(out))
	}
	t.Run("distributed replication matches the 0.18 trace", func(t *testing.T) {
		example := filepath.Join(root, "examples", "billing", "replication.amber")
		plan := `{"delay":[[1,2]],"partition":[[2,1,3,5]],"crash":[[2,7,9]]}`
		declared := execute(t, compiler, "simulate", example, "recover_replica")
		if declared != `{"ok":true,"tested":32}` {
			t.Fatalf("unexpected declared scenario result: %s", declared)
		}
		trace := execute(t, compiler, "run", example, "replication_recovers", "--seed", "9", "--faults", plan)
		const want = `{"result":true,"seed":9,"trace":[{"call":"sim.save","arguments":[5,42],"value":true},{"call":"sim.put_local","arguments":[2,5,9],"value":true},{"call":"sim.send","arguments":[1,2,88],"value":true},{"call":"sim.receive","arguments":[2],"value":"None"},{"call":"sim.send","arguments":[2,1,10],"value":false},{"call":"sim.receive","arguments":[2],"value":{"tag":"Some","values":[88]}},{"call":"sim.send","arguments":[1,2,99],"value":true},{"call":"sim.crash","arguments":[2,7],"value":false},{"call":"sim.alive","arguments":[2],"value":false},{"call":"sim.get_local","arguments":[2,5],"value":"None"},{"call":"sim.restart","arguments":[2,9],"value":true},{"call":"sim.alive","arguments":[2],"value":true},{"call":"sim.receive","arguments":[2],"value":"None"},{"call":"sim.get_local","arguments":[2,5],"value":"None"},{"call":"sim.load","arguments":[5],"value":42}],"faults":{"delay":[[1,2]],"partition":[[1,2,3,5]],"crash":[[2,7,9]]}}`
		if trace != want {
			t.Fatalf("unexpected replication trace\n%s", trace)
		}
		dir := t.TempDir()
		generated := filepath.Join(dir, "replication.go")
		binary := filepath.Join(dir, executable("replication"))
		invoke(t, "", example, generated)
		if err := command(root, "go", "build", "-o", binary, generated); err != nil {
			t.Fatal(err)
		}
		if direct := execute(t, binary, "-seed", "9", "-faults", plan, "replication_recovers"); direct != trace {
			t.Fatalf("generated executable trace differs\n%s", direct)
		}
		record := filepath.Join(dir, "record.json")
		writeFile(t, record, trace)
		if replay := execute(t, compiler, "run", example, "replication_recovers", "--replay", record); replay != trace {
			t.Fatalf("replay trace differs\n%s", replay)
		}
		for _, invalid := range []string{
			`{"crash":[[1,0,2]]}`, `{"delay":[[1,3],[1,4]]}`, `{"delay":[[1,null]]}`,
			`{"partition":[[2,2,1,3]]}`, `{"partition":[[1,2,1,3],[2,1,1,3]]}`, `{"crash":[[1,2,4294967296]]}`,
			`{"drop":[]}`, `{"write":[true]}`,
		} {
			invoke(t, "E_FAULT_PLAN", "run", example, "replication_recovers", "--faults", invalid)
		}
	})

	t.Run("distributed inboxes respect scheduling and lifecycle transitions", func(t *testing.T) {
		source := filepath.Join(t.TempDir(), "nodes.amber")
		const fixture = `module nodes layer application;
type Amount = Int where self > 0;
fn ordering() -> Pair<Bool, Option<Int>> effects {Network, Schedule} {
    return parallel { return sim.send(1, 2, 7); } and { return sim.receive(2); };
}
fn lifecycle() -> Bool effects {Process} {
    let first = sim.alive(2);
    let second = sim.alive(2);
    let third = sim.alive(2);
    let fourth = sim.alive(2);
    return !first && !second && !third && fourth;
}
fn queue() -> Pair<Option<Int>, Option<Int>> effects {Network, Clock} {
    let first = sim.send(-9, 2, 11);
    let second = sim.send(-9, 2, 22);
    let clock = sim.now();
    let earlier = sim.receive(2);
    return Pair::<Option<Int>, Option<Int>>.Both(earlier, sim.receive(2));
}
fn value_or_default(value: Option<Amount>) -> Amount effects {} {
    return match value { None => 1, Some(amount) => amount };
}
fn pick_node(node: Int) -> Option<Int> effects {Network} { return sim.receive(node); }
`
		writeFile(t, source, fixture)
		for seed, want := range map[string]string{
			"0": `{"tag":"Both","values":[true,{"tag":"Some","values":[7]}]}`,
			"2": `{"tag":"Both","values":[true,"None"]}`,
		} {
			output := execute(t, compiler, "run", source, "ordering", "--seed", seed)
			if !strings.HasPrefix(output, `{"result":`+want+`,`) {
				t.Fatalf("seed %s delivered the wrong value: %s", seed, output)
			}
		}
		type event struct {
			Call      string `json:"call"`
			Arguments []int  `json:"arguments"`
		}
		var observed struct {
			Result bool    `json:"result"`
			Trace  []event `json:"trace"`
		}
		lifecycle := execute(t, compiler, "run", source, "lifecycle", "--faults", `{"crash":[[4,1,4],[2,2,4],[2,1,3]]}`)
		if err := json.Unmarshal([]byte(lifecycle), &observed); err != nil || !observed.Result {
			t.Fatalf("unexpected lifecycle result: %s (%v)", lifecycle, err)
		}
		var transitions []event
		for _, event := range observed.Trace {
			if event.Call != "sim.alive" {
				transitions = append(transitions, event)
			}
		}
		if !reflect.DeepEqual(transitions, []event{
			{"sim.crash", []int{2, 1}}, {"sim.crash", []int{4, 1}},
			{"sim.restart", []int{2, 4}}, {"sim.restart", []int{4, 4}},
		}) {
			t.Fatalf("wrong lifecycle order: %v", transitions)
		}
		queue := execute(t, compiler, "run", source, "queue", "--faults", `{"delay":[[1,3]]}`)
		if !strings.HasPrefix(queue, `{"result":{"tag":"Both","values":[{"tag":"Some","values":[22]},{"tag":"Some","values":[11]}]},`) {
			t.Fatalf("delayed messages fail to preserve registration order among ready messages: %s", queue)
		}
		value := execute(t, compiler, "run", source, "value_or_default", "--args", `["None"]`)
		if value != `{"result":1,"seed":1,"trace":[]}` {
			t.Fatalf("incorrect Option<Amount> value: %s", value)
		}
		invoke(t, "argument violates refinement", "run", source, "value_or_default", "--args", `[{"tag":"Some","values":[0]}]`)
		analysis := execute(t, compiler, "spec-check", source, "pick_node")
		if !strings.Contains(analysis, `"unique_result":false`) {
			t.Fatalf("expected Option counterexample: %s", analysis)
		}
		for _, invalid := range []struct{ code, want string }{
			{`fn bad() -> Bool effects {} { return sim.alive(1); }`, "requires the Process effect"},
			{`fn bad() -> Bool effects {Process} { return sim.send(1,2,3); }`, "requires the Network effect"},
		} {
			writeFile(t, source, fixture+invalid.code)
			invoke(t, invalid.want, "check", source)
		}
		writeFile(t, source, fixture)
		sidecar := filepath.Join(filepath.Dir(source), "nodes_sim_test.amber")
		for _, invalid := range []struct{ code, want string }{
			{`simulation bad effects {} { seeds 1; faults { delay(1,2); delay(1,3); } invariant true; }`, "duplicate delay fault entry"},
			{`simulation bad effects {} { seeds 1; faults { partition(2,1,1,3); partition(1,2,1,3); } invariant true; }`, "duplicate partition fault entry"},
			{`simulation bad effects {} { seeds 1; faults { crash(2,9,7); } invariant true; }`, "fault intervals require"},
		} {
			writeFile(t, sidecar, invalid.code)
			invoke(t, invalid.want, "test", source, "--kind", "simulation")
		}
	})
}
