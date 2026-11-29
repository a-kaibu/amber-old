package main

import (
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func testSimulationEffects(t *testing.T, root, compiler string, invoke func(*testing.T, string, ...string)) {
	t.Run("seeded clock and random use a shared trace across calls", func(t *testing.T) {
		dir := t.TempDir()
		project := filepath.Join(dir, "sample.amber")
		const source = `module sim_test layer application;
type Sample = Int where self >= 0 && self < 100;
type Time = Int where self >= 1700000000;
enum Pair { Values(Int, Int) }
private fn roll() -> Sample effects {Random} { return sim.roll(); }
private fn now() -> Time effects {Clock} { return sim.now(); }
fn sample(take: Bool) -> Pair effects {Storage, Clock, Random}
    requires state(3) == 0;
    ensures state(3) >= 1700000000;
{
    let start = now();
    let saved = sim.save(3, start);
    let maybe = take && roll() >= 0;
    let stored = sim.load(3);
    return Pair.Values(if maybe { roll() } else { 0 }, now() - stored);
}
fn two_rolls() -> Pair effects {Random} { return Pair.Values(roll(), roll()); }
`
		writeFile(t, project, source)
		const first = `{"result":{"tag":"Values","values":[97,1]},"seed":7,"trace":[{"call":"sim.now","value":1700000000},{"call":"sim.save","arguments":[3,1700000000],"value":true},{"call":"sim.roll","value":98},{"call":"sim.load","arguments":[3],"value":1700000000},{"call":"sim.roll","value":97},{"call":"sim.now","value":1700000001}]}`
		const second = `{"result":{"tag":"Values","values":[0,1]},"seed":7,"trace":[{"call":"sim.now","value":1700000000},{"call":"sim.save","arguments":[3,1700000000],"value":true},{"call":"sim.load","arguments":[3],"value":1700000000},{"call":"sim.now","value":1700000001}]}`
		run := func(expected string, args ...string) {
			t.Helper()
			cmd := exec.Command(compiler, args...)
			cmd.Dir = root
			out, err := cmd.CombinedOutput()
			if err != nil || strings.TrimSpace(string(out)) != expected {
				t.Fatalf("amber %v returned %v\n%s\nexpected %s", args, err, out, expected)
			}
		}
		run(first, "run", project, "sample", "--args", "[true]", "--seed", "7")
		run(second, "run", project, "sample", "--args", "[false]", "--seed", "7")
		run(`{"result":{"tag":"Values","values":[48,67]},"seed":1,"trace":[{"call":"sim.roll","value":48},{"call":"sim.roll","value":67}]}`,
			"run", project, "two_rolls")
		recording := filepath.Join(dir, "recording.json")
		writeFile(t, recording, first)
		run(first, "run", project, "sample", "--args", "[true]", "--replay", recording)
		invoke(t, "E_REPLAY: evaluation differs", "run", project, "sample", "--args", "[false]", "--replay", recording)
		invoke(t, "unsigned 32-bit integer", "run", project, "sample", "--seed", "4294967296")
		invoke(t, "expected a JSON array", "run", project, "sample", "--args", "null")

		generated := filepath.Join(dir, "package.go")
		invoke(t, "", "package", project, "sample", generated)

		for _, program := range []struct {
			text string
			want string
		}{
			{`fn bad() -> Int effects {} { return if false { sim.roll() } else { 0 }; }`, "requires the Random effect"},
			{`fn bad() -> Int effects {Clock} { return roll(); }`, "requires the Random effect"},
			{`fn bad() -> Int effects {Clock, Clock} { return 0; }`, "duplicate effect Clock"},
			{`fn bad() -> Int effects {Clock} ensures sim.now() >= 0; { return 0; }`, "requires the Clock effect"},
			{`fn bad() -> Int effects {Random} ensures result == 48; { return roll(); }`, "contract or call obligation failed"},
			{`fn bad() -> Bool effects {Random} ensures result; { return roll() == roll(); }`, "contract or call obligation failed"},
		} {
			writeFile(t, project, source+program.text)
			invoke(t, program.want, "check", project)
		}
	})

	t.Run("billing checkout clock and random interoperate with project modules", func(t *testing.T) {
		project := t.TempDir()
		billing := filepath.Join(root, "examples", "billing")
		writeFile(t, filepath.Join(project, "ledger.amber"), readFile(t, filepath.Join(billing, "ledger.amber")))
		writeFile(t, filepath.Join(project, "checkout.amber"), readFile(t, filepath.Join(billing, "checkout.amber")))
		policy := filepath.Join(project, "policy.json")
		const allowed = `{"layers":{"domain":{"depends_on":[],"effects":[]},"application":{"depends_on":["domain"],"effects":["Clock","Random"]}}}`
		writeFile(t, policy, allowed)
		cmd := exec.Command(compiler, "run", project, "checkout.issue", "--args", "[100,25]", "--seed", "7")
		cmd.Dir = root
		result, err := cmd.CombinedOutput()
		const want = `{"result":{"tag":"Paid","values":[{"tag":"Issued","values":[75,1700000000,98]}]},"seed":7,"trace":[{"call":"sim.now","value":1700000000},{"call":"sim.roll","value":98}]}`
		if err != nil || strings.TrimSpace(string(result)) != want {
			t.Fatalf("billing checkout returned %v\n%s\nexpected %s", err, result, want)
		}
		for _, example := range []struct{ function, args, result string }{
			{"authorize", `[{"tag":"Declined","values":[25]}]`, `{"tag":"Err","values":[25]}`},
			{"successful_receipt", `[{"tag":"Err","values":[25]}]`, `"None"`},
			{"successful_receipt", `[{"tag":"Ok","values":[{"tag":"Issued","values":[75,1700000000,98]}]}]`,
				`{"tag":"Some","values":[{"tag":"Issued","values":[75,1700000000,98]}]}`},
		} {
			command := exec.Command(compiler, "run", project, "checkout."+example.function, "--args", example.args)
			command.Dir = root
			output, err := command.CombinedOutput()
			expected := `{"result":` + example.result + `,"seed":1,"trace":[]}`
			if err != nil || strings.TrimSpace(string(output)) != expected {
				t.Fatalf("%s returned %v\n%s\nexpected %s", example.function, err, output, expected)
			}
		}
		invoke(t, "argument violates refinement", "run", project, "checkout.successful_receipt", "--args", `[{"tag":"Err","values":[-1]}]`)
		invoke(t, "", "spec-check", project)
		invoke(t, "", "compare", project, project)
		writeFile(t, policy, strings.Replace(allowed, `,"Random"`, "", 1))
		invoke(t, "layer application does not allow Random", "check", project)
	})
}

func testSimulationScenarios(t *testing.T, root, compiler string, invoke func(*testing.T, string, ...string)) {
	t.Run("sweep and simulate record the first failure", func(t *testing.T) {
		dir := t.TempDir()
		source := filepath.Join(dir, "sampling.amber")
		sample := readFile(t, filepath.Join(root, "examples", "verified", "sampling.amber"))
		writeFile(t, source, sample)
		sidecar := filepath.Join(dir, "sampling_sim_test.amber")
		scenarios := readFile(t, filepath.Join(root, "examples", "verified", "sampling_sim_test.amber"))
		writeFile(t, sidecar, scenarios)
		command := func(code int, expected string, args ...string) {
			t.Helper()
			cmd := exec.Command(compiler, args...)
			cmd.Dir = root
			out, err := cmd.CombinedOutput()
			actualCode := cmd.ProcessState
			if actualCode == nil || actualCode.ExitCode() != code || strings.TrimSpace(string(out)) != expected {
				t.Fatalf("amber %v returned %v\n%s\nexpected exit %d and %s", args, err, out, code, expected)
			}
		}
		record := filepath.Join(dir, "runs", "failure.json")
		command(0, `{"ok":true,"tested":4}`, "sweep", source, "below_limit", "--args", "[100]", "--seeds", "4", "--record", record)
		const failure = `{"result":false,"seed":7,"trace":[{"call":"sim.roll","value":98}]}`
		command(1, `{"ok":false,"tested":2,"first_failure":`+failure+`}`, "sweep", source, "below_limit", "--args", "[98]", "--start-seed", "6", "--seeds", "10", "--record", record)
		if got := strings.TrimSpace(readFile(t, record)); got != failure {
			t.Fatalf("record = %s, want %s", got, failure)
		}
		command(0, failure, "run", source, "below_limit", "--args", "[98]", "--replay", record)
		command(0, `{"ok":true,"tested":1}`, "sweep", source, "below_limit", "--args", "[100]", "--start-seed", "4294967295", "--seeds", "1")
		invoke(t, "sweep seed range must be nonempty", "sweep", source, "below_limit", "--start-seed", "4294967295", "--seeds", "2")
		invoke(t, "sweep seed range must be nonempty", "sweep", source, "below_limit", "--seeds", "0")

		command(0, `{"ok":true,"tested":3}`, "simulate", source, "starts_at_epoch")
		command(0, `{"ok":true,"scenarios":{"samples_are_bounded":{"ok":true,"tested":100},"starts_at_epoch":{"ok":true,"tested":3}}}`, "simulate", source)
		invoke(t, "unknown simulation", "simulate", source, "below_limit")
		writeFile(t, source, sample+`
fn numeric() -> Int effects {} { return 1; }
`)
		writeFile(t, sidecar, scenarios+`
simulation z_later effects {Clock} { seeds 1; assert starts_at_epoch(); }
simulation mid_breaks effects {} { seeds 8; assert false; }
`)
		invoke(t, "runnable function returning Bool", "sweep", source, "numeric")
		const broken = `{"result":false,"seed":0,"trace":[]}`
		command(1, `{"ok":false,"failed":"mid_breaks","scenarios":{"mid_breaks":{"ok":false,"tested":1,"first_failure":`+broken+`}}}`, "simulate", source, "--record", record)
		command(0, broken, "run", source, "mid_breaks", "--replay", record, "--tests")

		baseline := filepath.Join(dir, "approved.txt")
		invoke(t, "", "snapshot", source, baseline)
		writeFile(t, sidecar, strings.Replace(readFile(t, sidecar), "seeds 8;", "seeds 9;", 1))
		invoke(t, "baseline mismatch", "gate", source, baseline)

		for _, invalid := range []struct{ code, want string }{
			{`simulation bad effects {} { seeds 0; invariant true; }`, "seed count must be between"},
			{`simulation bad effects {} { seeds 4294967297; invariant true; }`, "seed count must be between"},
			{`simulation bad effects {} { seeds 1; invariant 42; }`, "expected Bool"},
			{`simulation bad effects {} { seeds 1; invariant sim.roll() >= 0; }`, "requires the Random effect"},
			{`simulation bad effects {Random} { seeds 1; invariant below_limit(-1); }`, "simulation invariant cannot be evaluated safely"},
			{`simulation below_limit effects {} { seeds 1; invariant true; }`, "duplicate callable"},
		} {
			writeFile(t, sidecar, invalid.code)
			invoke(t, invalid.want, "test", source, "--kind", "simulation")
		}
	})
}
