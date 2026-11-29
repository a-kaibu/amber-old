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
		checkout := readFile(t, filepath.Join(billing, "checkout.amber"))
		checkout, _, found := strings.Cut(checkout, "fn authorize(")
		if !found {
			t.Fatal("expected the billing checkout to include its generic examples")
		}
		writeFile(t, filepath.Join(project, "checkout.amber"), checkout)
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
		writeFile(t, policy, strings.Replace(allowed, `,"Random"`, "", 1))
		invoke(t, "layer application does not allow Random", "check", project)
	})
}
