package main

import (
	"encoding/json"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
)

func testContractAnalysis(t *testing.T, root, work, compiler string, invoke func(*testing.T, string, ...string)) {
	t.Run("compare checks previously valid inputs and guarantees", func(t *testing.T) {
		previous := filepath.Join(work, "compare-previous.amber")
		current := filepath.Join(work, "compare-current.amber")
		type diagnostic struct {
			Code           string         `json:"code"`
			Counterexample map[string]any `json:"counterexample"`
			Added          []string       `json:"added"`
		}
		type comparison struct {
			Compatible bool `json:"compatible"`
			Functions  map[string]struct {
				Compatible  bool         `json:"compatible"`
				Parameters  []string     `json:"parameters"`
				Diagnostics []diagnostic `json:"diagnostics"`
			} `json:"functions"`
			Structural map[string]any `json:"structural_changes"`
		}
		comparePaths := func(t *testing.T, oldPath, newPath string, compatible bool) comparison {
			t.Helper()
			cmd := exec.Command(compiler, "--json", "compare", newPath, oldPath)
			cmd.Dir = root
			out, err := cmd.CombinedOutput()
			if (err == nil) != compatible {
				t.Fatalf("compare returned %v, expected compatibility %t\n%s", err, compatible, out)
			}
			var report comparison
			if err := json.Unmarshal(out, &report); err != nil || report.Compatible != compatible {
				t.Fatalf("invalid comparison result: %v\n%s", err, out)
			}
			return report
		}
		compare := func(t *testing.T, oldSource, newSource string, compatible bool) comparison {
			t.Helper()
			writeFile(t, previous, oldSource)
			writeFile(t, current, newSource)
			return comparePaths(t, previous, current, compatible)
		}

		const header = "module ledger layer domain;\n"
		report := compare(t, header+
			"fn f(x: Int) -> Int effects {} requires x >= 0; ensures result == x; { return x; }", header+
			"fn f(y: Int) -> Int effects {} requires y > 0; ensures true; { return y; }", false)
		changes := report.Functions["f"].Diagnostics
		if len(changes) != 2 || changes[0].Code != "E_STRONGER_PRECONDITION" ||
			changes[0].Counterexample["arg[0]"] != "0" || changes[1].Code != "E_WEAKER_POSTCONDITION" {
			t.Fatalf("unexpected diagnostics: %#v", changes)
		}
		compare(t, header+
			"fn f(x: Int) -> Int effects {} requires x > 0; ensures result >= 0; { return x; }", header+
			"fn f(renamed: Int) -> Int effects {} requires renamed >= 0; ensures result == renamed; { return renamed; }", true)

		const variants = "enum Box { Some(Int), None } enum Wrap { Item(Box), Empty }\n"
		report = compare(t, header+variants+
			"fn f(x: Wrap) -> Bool effects {} requires x == Wrap.Item(Box.Some(-3)); { return true; }", header+variants+
			"fn f(x: Wrap) -> Bool effects {} requires x == Wrap.Empty; { return true; }", false)
		changes = report.Functions["f"].Diagnostics
		if len(changes) != 1 || changes[0].Code != "E_STRONGER_PRECONDITION" {
			t.Fatalf("unexpected nested counterexample: %#v", changes)
		}
		witness, err := json.Marshal(changes[0].Counterexample["arg[0]"])
		if err != nil || string(witness) != `{"tag":"Item","values":[{"tag":"Some","values":["-3"]}]}` {
			t.Fatalf("unexpected typed counterexample: %s, %v", witness, err)
		}

		report = compare(t, header+"fn f() -> Int effects {} { return 1; }", header+
			"fn f() -> Int effects {Storage} { return 1; }", false)
		changes = report.Functions["f"].Diagnostics
		if len(changes) != 1 || changes[0].Code != "E_ADDED_EFFECTS" || strings.Join(changes[0].Added, " ") != "Storage" {
			t.Fatalf("unexpected effect diagnostics: %#v", changes)
		}
		compare(t, header+
			"fn f() -> Int effects {Storage} ensures state(1) == old_state(1); { return 1; }", header+
			"fn f() -> Int effects {} { return 1; }", true)

		report = compare(t, header+
			"fn removed() -> Int effects {} { return 0; } fn changed(x: Int) -> Int effects {} { return x; }", header+
			"fn changed(x: Bool) -> Bool effects {} { return x; }", false)
		if report.Functions["removed"].Diagnostics[0].Code != "E_REMOVED_FUNCTION" ||
			report.Functions["changed"].Diagnostics[0].Code != "E_CHANGED_SIGNATURE" {
			t.Fatalf("unexpected signature diagnostics: %#v", report.Functions)
		}

		report = compare(t, header+"type Amount = Int where self > 0;", header+"type Amount = Int where self >= 0;", false)
		if types, ok := report.Structural["types"].([]any); !ok || len(types) != 1 || types[0] != "Amount" || len(report.Functions) != 0 {
			t.Fatalf("unexpected structural comparison: %#v", report)
		}

		previousProject, currentProject := t.TempDir(), t.TempDir()
		for _, project := range []string{previousProject, currentProject} {
			writeFile(t, filepath.Join(project, "module.amber"), header+"fn f() -> Int effects {} { return 0; }")
			writeFile(t, filepath.Join(project, "policy.json"), `{"layers":{"domain":{"depends_on":[],"effects":[]}}}`)
		}
		report = comparePaths(t, previousProject, currentProject, true)
		if !report.Functions["ledger.f"].Compatible {
			t.Fatalf("expected qualified function report: %#v", report)
		}
		writeFile(t, filepath.Join(currentProject, "policy.json"), `{"layers":{"domain":{"depends_on":[],"effects":["Storage"]}}}`)
		report = comparePaths(t, previousProject, currentProject, false)
		if report.Structural["policy"] != true || len(report.Functions) != 0 {
			t.Fatalf("unexpected policy comparison: %#v", report)
		}
	})

	t.Run("spec-check distinguishes restrictive, unique, and type-only contracts", func(t *testing.T) {
		const sourceCode = `module compare_spec layer domain;
fn exact(input: Int) -> Int effects {} ensures result == input; { return input; }
fn partial(input: Int) -> Int effects {}
    requires input >= 2;
    ensures result >= input;
{ return input; }
fn unconstrained() -> Bool effects {} ensures result || !result; { return true; }
fn storage() -> Int effects {Storage} ensures result == state(1); {
    let saved = sim.save(1, 0);
    return 0;
}
`
		source := filepath.Join(work, "spec-check.amber")
		writeFile(t, source, sourceCode)
		type analysis struct {
			TypeOnly     bool `json:"type_only"`
			UniqueResult bool `json:"unique_result"`
			Example      *struct {
				Arguments map[string]any `json:"arguments"`
				Results   []any          `json:"results"`
			} `json:"example"`
		}
		readAnalysis := func(function ...string) map[string]analysis {
			t.Helper()
			cmd := exec.Command(compiler, append([]string{"spec-check", source}, function...)...)
			cmd.Dir = root
			out, err := cmd.CombinedOutput()
			if err != nil {
				t.Fatalf("spec-check returned %v\n%s", err, out)
			}
			var report struct {
				Functions map[string]analysis `json:"functions"`
			}
			if err := json.Unmarshal(out, &report); err != nil {
				t.Fatalf("invalid report: %v\n%s", err, out)
			}
			return report.Functions
		}
		reports := readAnalysis()
		if len(reports) != 4 || reports["exact"].TypeOnly || !reports["exact"].UniqueResult || reports["exact"].Example != nil {
			t.Fatalf("unexpected report for an exact contract: %#v", reports)
		}
		partial := reports["partial"]
		if partial.UniqueResult || partial.TypeOnly || partial.Example == nil || len(partial.Example.Results) != 2 {
			t.Fatalf("unexpected report for a partially specified contract: %#v", partial)
		}
		parseInt := func(value any) int {
			t.Helper()
			raw, ok := value.(string)
			n, err := strconv.Atoi(raw)
			if !ok || err != nil {
				t.Fatalf("expected an exact integer string, got %v", value)
			}
			return n
		}
		input := parseInt(partial.Example.Arguments["input"])
		if input < 2 {
			t.Fatalf("invalid example argument: %#v", partial.Example)
		}
		for _, result := range partial.Example.Results {
			if parseInt(result) < input {
				t.Fatalf("invalid example result: %#v", partial.Example)
			}
		}
		if partial.Example.Results[0] == partial.Example.Results[1] {
			t.Fatalf("example results must differ: %#v", partial.Example)
		}
		unconstrained := reports["unconstrained"]
		if !unconstrained.TypeOnly || unconstrained.UniqueResult || unconstrained.Example == nil ||
			len(unconstrained.Example.Results) != 2 || unconstrained.Example.Results[0] == unconstrained.Example.Results[1] {
			t.Fatalf("unexpected report for a type-only contract: %#v", unconstrained)
		}
		if reports["storage"].UniqueResult || reports["storage"].Example == nil {
			t.Fatalf("arbitrary final states can admit different results: %#v", reports["storage"])
		}
		selected := readAnalysis("exact")
		if len(selected) != 1 || !selected["exact"].UniqueResult {
			t.Fatalf("unexpected selected function report: %#v", selected)
		}
		invoke(t, "E_SPEC_ANALYSIS: unknown function declaration missing", "spec-check", source, "missing")
	})
}
