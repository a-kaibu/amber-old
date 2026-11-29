package main

import (
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func testFileWorkflow(t *testing.T, root, compiler string, invoke func(*testing.T, string, ...string)) {
	t.Run("test sidecars are isolated and protected by the gate", func(t *testing.T) {
		example := filepath.Join(root, "examples", "verified", "inventory")
		project := t.TempDir()
		for _, name := range []string{"inventory.amber", "inventory_test.amber", "inventory_sim_test.amber", "policy.json"} {
			writeFile(t, filepath.Join(project, name), readFile(t, filepath.Join(example, name)))
		}
		run := func(exit int, args ...string) string {
			t.Helper()
			cmd := exec.Command(compiler, args...)
			cmd.Dir = root
			out, err := cmd.CombinedOutput()
			if cmd.ProcessState == nil || cmd.ProcessState.ExitCode() != exit {
				t.Fatalf("amber %v returned %v\n%s\nexpected exit %d", args, err, out, exit)
			}
			return strings.TrimSpace(string(out))
		}
		all := run(0, "test", project)
		for _, fragment := range []string{
			`"kind":"simulation","ok":true,"tested":1000`,
			`"kind":"fuzz","ok":true,"tested":12`,
			`"kind":"property","ok":true`,
			`"name":"inventory.reserve_exact_stock","kind":"test"`,
		} {
			if !strings.Contains(all, fragment) {
				t.Fatalf("test report is missing %s: %s", fragment, all)
			}
		}
		if strings.Contains(all, "reserve_cost") {
			t.Fatalf("benchmarks ran in the ordinary test suite: %s", all)
		}
		filtered := run(0, "test", project, "--filter", "reserve_success")
		if filtered != `{"ok":true,"results":[{"name":"inventory.reserve_success","kind":"test","ok":true,"tested":1}]}` {
			t.Fatalf("wrong name selection: %s", filtered)
		}
		property := run(0, "test", project, "--kind", "property")
		if property != `{"ok":true,"results":[{"name":"inventory.stock_conservation","kind":"property","ok":true}]}` {
			t.Fatalf("wrong property selection: %s", property)
		}
		benchmark := run(0, "bench", project, "--iterations", "3")
		if !strings.Contains(benchmark, `"name":"inventory.reserve_cost","kind":"benchmark","ok":true,"tested":3,"duration_ns":`) {
			t.Fatalf("missing benchmark result: %s", benchmark)
		}

		out := t.TempDir()
		artifact := filepath.Join(out, executable("inventory"))
		run(0, "build", project, "-o", artifact)
		call(t, artifact, `{"function":"inventory.reserve","args":[10,3]}`, "7", false)
		call(t, artifact, `{"function":"inventory.checkout_with_storage_failure","args":[]}`, "unknown function", true)
		call(t, artifact, `{"tests":{}}`, `{"ok":true,"results":[]}`, false)

		baseline := filepath.Join(out, "approved.txt")
		generated := filepath.Join(out, "inventory.go")
		run(0, "snapshot", project, baseline)
		run(0, "gate", project, baseline, generated)
		if strings.Contains(readFile(t, generated), "reserve_success") {
			t.Fatal("gate output included test declarations")
		}
		production := filepath.Join(project, "inventory.amber")
		source := readFile(t, production)
		bodyHash := func() string {
			t.Helper()
			var report struct {
				Hash string `json:"body_hash"`
			}
			if err := json.Unmarshal([]byte(run(0, "patch", project, "--body-hash", "inventory.checkout")), &report); err != nil || len(report.Hash) != 64 {
				t.Fatalf("invalid patch body hash: %v, %q", err, report.Hash)
			}
			return report.Hash
		}
		originalHash := bodyHash()
		candidate := filepath.Join(out, "patch.json")
		writeCandidate := func(hash, body string) {
			t.Helper()
			value, err := json.Marshal(map[string]string{"function": "inventory.checkout", "expected_body_hash": hash, "body": body})
			if err != nil {
				t.Fatal(err)
			}
			writeFile(t, candidate, string(value))
		}
		writeCandidate(originalHash, "{ return false; }")
		invoke(t, "E_GATE_TEST", "patch", project, candidate, "--baseline", baseline, "--write")
		if readFile(t, production) != source {
			t.Fatal("rejected patch modified production source")
		}
		writeFile(t, production, strings.Replace(source, "return sim.save(1, 7) && (sim.save(2, 5) || sim.save(2, 5));", "return false;", 1))
		untouched := filepath.Join(out, "untouched.go")
		writeFile(t, untouched, "keep this output")
		invoke(t, "E_GATE_TEST", "gate", project, baseline, untouched)
		if readFile(t, untouched) != "keep this output" {
			t.Fatal("failed gate replaced an existing artifact")
		}
		writeFile(t, production, source)
		writeCandidate(originalHash, "{\n    let first = sim.save(1, 7);\n    return first && (sim.save(2, 5) || sim.save(2, 5));\n}")
		run(0, "patch", project, candidate, "--baseline", baseline)
		if readFile(t, production) != source {
			t.Fatal("patch dry run modified production source")
		}
		run(0, "patch", project, candidate, "--baseline", baseline, "--write")
		if bodyHash() == originalHash {
			t.Fatal("verified patch did not update the body")
		}
		invoke(t, "E_STALE_PATCH", "patch", project, candidate, "--baseline", baseline, "--write")
		writeFile(t, production, source)

		sidecar := filepath.Join(project, "inventory_test.amber")
		approved := readFile(t, sidecar)
		writeFile(t, sidecar, strings.Replace(approved, "== 7", "== 8", 1))
		if failed := run(1, "test", project, "--filter", "reserve_success"); !strings.Contains(failed, `"ok":false`) {
			t.Fatalf("incorrect concrete assertion unexpectedly passed: %s", failed)
		}
		invoke(t, "baseline mismatch", "gate", project, baseline)
		writeFile(t, sidecar, approved+`
property incorrect(stock: Stock) { assert stock < 0; }
fuzz never_positive(stock: Stock) requires stock > 0; {
    cases 2;
    assert stock == 0;
}
`)
		run(0, "test", project, "--filter", "reserve_success")
		invoke(t, "property failed: incorrect", "test", project, "--kind", "property")
		propertyRecord := filepath.Join(out, "recordings", "incorrect.json")
		propertyFailure := run(1, "test", project, "--kind", "property", "--filter", "incorrect", "--record", propertyRecord)
		if !strings.Contains(propertyFailure, `"arguments":[0]`) || run(1, "test", project, "--replay", propertyRecord) != propertyFailure {
			t.Fatalf("property counterexample was not replayed: %s", propertyFailure)
		}
		writeFile(t, sidecar, strings.Replace(readFile(t, sidecar), "assert stock < 0;", "assert stock >= 0;", 1))
		if repaired := run(0, "test", project, "--replay", propertyRecord); !strings.Contains(repaired, `"kind":"property","ok":true,"tested":1`) {
			t.Fatalf("replaying the repaired property did not pass: %s", repaired)
		}
		recording := filepath.Join(out, "recordings", "never_positive.json")
		fuzz := run(1, "test", project, "--filter", "never_positive", "--kind", "fuzz", "--record", recording)
		var report struct {
			Results []struct {
				Arguments []int `json:"arguments"`
				Tested    int   `json:"tested"`
			} `json:"results"`
		}
		if err := json.Unmarshal([]byte(fuzz), &report); err != nil || len(report.Results) != 1 || report.Results[0].Tested != 1 ||
			len(report.Results[0].Arguments) != 1 || report.Results[0].Arguments[0] <= 0 {
			t.Fatalf("fuzz report did not preserve its first admissible counterexample: %s (%v)", fuzz, err)
		}
		if replayed := run(1, "test", project, "--replay", recording); replayed != fuzz {
			t.Fatalf("replaying the recorded input changed the failure: %s", replayed)
		}
		writeFile(t, sidecar, strings.ReplaceAll(readFile(t, sidecar), "assert stock == 0;", "assert stock > 0;"))
		if repaired := run(0, "test", project, "--replay", recording); repaired != `{"ok":true,"results":[{"name":"inventory.never_positive","kind":"fuzz","ok":true,"tested":1}]}` {
			t.Fatalf("replaying the fix should run exactly the recorded case: %s", repaired)
		}
		if err := os.Remove(sidecar); err != nil {
			t.Fatal(err)
		}
		invoke(t, "baseline mismatch", "gate", project, baseline)

		writeFile(t, production, source+"\ntest misplaced { assert true; }\n")
		invoke(t, "E_TEST_FILE", "build", project, "-o", artifact)
		writeFile(t, production, source+"\nsimulation misplaced effects {} { seeds 1; invariant true; }\n")
		invoke(t, "E_TEST_FILE", "build", production, "-o", artifact)
		invoke(t, "E_TEST_FILE", "check", production)
		writeFile(t, production, source+"\nfn leak() -> Bool effects {Storage} { return checkout_with_storage_failure(); }\n")
		invoke(t, "E_TEST_FILE: implementation cannot call a test declaration", "test", project)
		writeFile(t, production, source)
		writeFile(t, sidecar, "fn misplaced() -> Bool effects {} { return true; }")
		invoke(t, "E_TEST_FILE: test files contain", "test", project)
		run(0, "build", project, "-o", artifact)
	})
}
