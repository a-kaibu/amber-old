package main

import (
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func testStorageFaults(t *testing.T, root, compiler string, invoke func(*testing.T, string, ...string)) {
	t.Run("storage failure follows evaluation order and preserves state", func(t *testing.T) {
		dir := t.TempDir()
		source := filepath.Join(dir, "storage.amber")
		const program = `module storage layer application;
enum Receipt { Seen(Bool, Int) }

fn write(key: Int, value: Int) -> Bool effects {Storage}
    ensures if result { state(key) == value } else { state(key) == old_state(key) };
{
    return sim.save(key, value);
}

fn send() -> Receipt effects {Storage}
    ensures match result {
        Seen(saved, value) => if saved { value == 22 } else { value == old_state(1) },
    };
{
    return Receipt.Seen(write(1, 22), sim.load(1));
}

fn retry() -> Bool effects {Storage} {
    return write(1, 22) || write(1, 22);
}

fn preserve() -> Int effects {Storage} {
    let first = sim.save(1, 5);
    return if write(1, 22) { sim.load(1) } else { sim.load(1) };
}

fn must_save() -> Bool effects {Storage}
    ensures result;
    ensures state(1) == 22;
{
    return write(1, 22);
}

fn demands_callee_contract() -> Bool effects {Storage} {
    return must_save();
}
`
		const scenarios = `
simulation fail_first effects {Storage} {
    seeds 2;
    fail_writes {1}
    invariant retry();
}

simulation fail_both effects {Storage} {
    seeds 3;
    faults { write(2); write(1); }
    invariant retry();
}
`
		writeFile(t, source, program)
		sidecar := filepath.Join(dir, "storage_sim_test.amber")
		writeFile(t, sidecar, scenarios)
		run := func(expectedCode int, expected string, args ...string) {
			t.Helper()
			cmd := exec.Command(compiler, args...)
			cmd.Dir = root
			output, err := cmd.CombinedOutput()
			state := cmd.ProcessState
			if state == nil || state.ExitCode() != expectedCode || strings.TrimSpace(string(output)) != expected {
				t.Fatalf("amber %v returned %v\n%s\nexpected exit %d and %s", args, err, output, expectedCode, expected)
			}
		}
		const writeFalse = `{"call":"sim.save","arguments":[1,22],"value":false}`
		const writeTrue = `{"call":"sim.save","arguments":[1,22],"value":true}`
		const readZero = `{"call":"sim.load","arguments":[1],"value":0}`
		const readTwentyTwo = `{"call":"sim.load","arguments":[1],"value":22}`
		run(0, `{"result":{"tag":"Seen","values":[true,22]},"seed":1,"trace":[`+writeTrue+`,`+readTwentyTwo+`]}`, "run", source, "send")
		run(0, `{"result":{"tag":"Seen","values":[false,0]},"seed":1,"trace":[`+writeFalse+`,`+readZero+`],"faults":{"write":[1]}}`, "run", source, "send", "--faults", "[1]")
		run(0, `{"result":5,"seed":1,"trace":[{"call":"sim.save","arguments":[1,5],"value":true},`+writeFalse+`,{"call":"sim.load","arguments":[1],"value":5}],"faults":{"write":[2]}}`, "run", source, "preserve", "--faults", `{"write":[2]}`)
		run(0, `{"result":true,"seed":1,"trace":[`+writeTrue+`]}`, "run", source, "retry")
		run(0, `{"result":true,"seed":1,"trace":[`+writeFalse+`,`+writeTrue+`],"faults":{"write":[1]}}`, "run", source, "retry", "--faults", "[1]")
		run(0, `{"ok":true,"tested":2}`, "simulate", source, "fail_first")

		record := filepath.Join(dir, "record.json")
		const failure = `{"result":false,"seed":0,"trace":[` + writeFalse + `,` + writeFalse + `],"faults":{"write":[1,2]}}`
		const report = `{"ok":false,"tested":1,"first_failure":` + failure + `}`
		run(1, report, "simulate", source, "fail_both", "--record", record)
		run(0, failure, "run", source, "fail_both", "--replay", record, "--tests")
		run(1, report, "sweep", source, "retry", "--seeds", "3", "--faults", `{"write":[2,1]}`, "--record", record)
		run(0, failure, "run", source, "retry", "--replay", record)
		invoke(t, "E_REPLAY: evaluation differs", "run", source, "retry", "--replay", record, "--faults", "[]")
		run(0, `{"result":true,"seed":1,"trace":[`+writeTrue+`]}`, "run", source, "must_save")
		invoke(t, "E_FAULT_CONTRACT", "run", source, "must_save", "--faults", "[1]")
		invoke(t, "E_FAULT_CONTRACT", "run", source, "demands_callee_contract", "--faults", "[1]")
		for _, faults := range []string{"[0]", "[1,1]", "[-1]", "[4294967296]", `{"write":null}`, `{"unknown":[1]}`} {
			invoke(t, "E_FAULT_PLAN", "run", source, "send", "--faults", faults)
		}

		writeFile(t, sidecar, `simulation invalid effects {Storage} { seeds 1; fail_writes {1} invariant must_save(); }`)
		invoke(t, "E_FAULT_CONTRACT", "test", source, "--kind", "simulation")
		writeFile(t, sidecar, `simulation duplicate effects {Storage} { seeds 1; fail_writes {01} faults { write(1); } invariant retry(); }`)
		invoke(t, "E_FAULT_PLAN: duplicate write fault entry", "test", source, "--kind", "simulation")
	})
}
