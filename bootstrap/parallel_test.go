package main

import (
	"encoding/json"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func testParallel(t *testing.T, root, compiler string, invoke func(*testing.T, string, ...string)) {
	output := func(t *testing.T, exit int, args ...string) string {
		t.Helper()
		cmd := exec.Command(compiler, args...)
		cmd.Dir = root
		data, err := cmd.CombinedOutput()
		if cmd.ProcessState == nil || cmd.ProcessState.ExitCode() != exit {
			t.Fatalf("amber %v returned %v\n%s\nexpected exit %d", args, err, data, exit)
		}
		return strings.TrimSpace(string(data))
	}
	expect := func(t *testing.T, exit int, want string, args ...string) {
		t.Helper()
		if got := output(t, exit, args...); got != want {
			t.Fatalf("amber %v returned %s, expected %s", args, got, want)
		}
	}

	t.Run("parallel reproduces the 0.18 race and retry scenario", func(t *testing.T) {
		project := filepath.Join(root, "examples", "billing", "concurrency.amber")
		record := filepath.Join(t.TempDir(), "race.json")
		report := output(t, 1, "sweep", project, "racy_receipts", "--seeds", "100", "--record", record)
		var sweep struct {
			Tested uint64          `json:"tested"`
			First  json.RawMessage `json:"first_failure"`
		}
		if err := json.Unmarshal([]byte(report), &sweep); err != nil || sweep.Tested != 3 {
			t.Fatalf("expected first failure at seed 2, got %s (%v)", report, err)
		}
		const trace = `{"result":false,"seed":2,"trace":[{"call":"sim.schedule","arguments":[0,0],"value":1},{"call":"sim.load","arguments":[1],"value":0},{"call":"sim.schedule","arguments":[0,0],"value":0},{"call":"sim.load","arguments":[1],"value":0},{"call":"sim.schedule","arguments":[0,1],"value":1},{"call":"sim.save","arguments":[1,1],"value":true},{"call":"sim.schedule","arguments":[0,1],"value":0},{"call":"sim.save","arguments":[1,1],"value":true},{"call":"sim.load","arguments":[1],"value":1}]}`
		if string(sweep.First) != trace {
			t.Fatalf("incorrect fault trace\n%s", sweep.First)
		}
		expect(t, 0, trace, "run", project, "racy_receipts", "--replay", record)
		invoke(t, "E_REPLAY: evaluation differs", "run", project, "racy_receipts", "--replay", record, "--seed", "0")
		expect(t, 0, `{"ok":true,"tested":100}`, "simulate", project, "receipt_write_retry")
	})

	t.Run("parallel joins typed results in source order and nests atomically", func(t *testing.T) {
		source := filepath.Join(t.TempDir(), "ordered.amber")
		const fixture = `module example layer application;
type Amount = Int where self > 0;
enum Parcel { Packed(Pair<Bool, Amount>) }
fn ordered(amount: Amount) -> Pair<Bool, Amount> effects {Schedule}
    ensures result == Pair::<Bool, Amount>.Both(true, amount);
{
    return parallel { return true; } and { return amount; };
}
fn nested() -> Pair<Pair<Int, Int>, Int> effects {Schedule, Random} {
    return parallel {
        let local = parallel { return sim.roll(); } and { return sim.roll(); };
        return local;
    } and { return sim.roll(); };
}
fn pick(value: Pair<Bool, Amount>) -> Amount effects {} {
    return match value { Both(flag, amount) => amount, };
}
fn unwrap(parcel: Parcel) -> Amount effects {} {
    return match parcel { Packed(value) => match value { Both(flag, amount) => amount, }, };
}
fn read_only() -> Pair<Int, Int> effects {Schedule, Storage}
    ensures state(1) == old_state(1);
    ensures result == Pair::<Int, Int>.Both(old_state(1), old_state(1));
{
    return parallel { return sim.load(1); } and { return sim.load(1); };
}
`
		writeFile(t, source, fixture)
		expect(t, 0, `{"result":{"tag":"Both","values":[true,20]},"seed":0,"trace":[{"call":"sim.schedule","arguments":[0,0],"value":0},{"call":"sim.schedule","arguments":[0,0],"value":1}]}`,
			"run", source, "ordered", "--args", "[20]", "--seed", "0")
		expect(t, 0, `{"result":{"tag":"Both","values":[true,20]},"seed":2,"trace":[{"call":"sim.schedule","arguments":[0,0],"value":1},{"call":"sim.schedule","arguments":[0,0],"value":0}]}`,
			"run", source, "ordered", "--args", "[20]", "--seed", "2")
		expect(t, 0, `{"result":{"tag":"Both","values":[{"tag":"Both","values":[97,76]},98]},"seed":7,"trace":[{"call":"sim.schedule","arguments":[0,0],"value":1},{"call":"sim.roll","value":98},{"call":"sim.schedule","arguments":[0,0],"value":0},{"call":"sim.schedule","arguments":[1,0],"value":0},{"call":"sim.roll","value":97},{"call":"sim.schedule","arguments":[1,0],"value":1},{"call":"sim.roll","value":76},{"call":"sim.schedule","arguments":[0,1],"value":0}]}`,
			"run", source, "nested", "--seed", "7")
		expect(t, 0, `{"result":42,"seed":1,"trace":[]}`, "run", source, "pick", "--args", `[{"tag":"Both","values":[true,42]}]`)
		expect(t, 0, `{"result":42,"seed":1,"trace":[]}`, "run", source, "unwrap", "--args", `[{"tag":"Packed","values":[{"tag":"Both","values":[true,42]}]}]`)
		invoke(t, "argument violates refinement", "run", source, "pick", "--args", `[{"tag":"Both","values":[true,0]}]`)
		model := output(t, 0, "spec-check", source, "nested")
		if !strings.Contains(model, `"results":[{"tag":"Both","values":[{"tag":"Both"`) {
			t.Fatalf("expected nested Pair counterexamples, got %s", model)
		}

		for _, example := range []struct{ fragment, want string }{
			{`fn bad() -> Bool effects {} { return if false { match parallel { return true; } and { return true; } { Both(x,y) => x && y } } else { true }; }`, "requires the Schedule effect"},
			{`fn need(x: Amount) -> Amount effects {} { return x; } fn bad() -> Pair<Int,Bool> effects {Schedule} { return parallel { return need(0); } and { return false; }; }`, "contract or call obligation failed"},
			{`fn bad() -> Pair<Bool,Int> effects {Schedule} { return parallel { return 1; } and { return 2; }; }`, "expected Bool"},
			{`enum Cyclic { Loop(Pair<Int,Cyclic>) }`, "recursive enum payload type"},
		} {
			writeFile(t, source, fixture+example.fragment)
			invoke(t, example.want, "check", source)
		}
	})
}
