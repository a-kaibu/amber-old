package runtime

import (
	"bytes"
	"encoding/json"
	"maps"
	"math/big"
	"slices"
	"strings"
	"time"
)

// TestTarget is compiler-generated metadata for one test declaration.
type TestTarget struct {
	Kind, Name, Inputs string
	Run                SimulationEntry
}

type testSelection struct {
	Kind       string         `json:"kind"`
	Filter     string         `json:"filter"`
	Iterations uint32         `json:"iterations"`
	Replay     *testRecording `json:"replay,omitempty"`
}

type testRecording struct {
	Schema    string          `json:"schema"`
	Name      string          `json:"name"`
	Kind      string          `json:"kind"`
	Arguments Arguments       `json:"arguments"`
	Seed      *uint32         `json:"seed"`
	Faults    *faultPlan      `json:"faults,omitempty"`
	Foreign   *[]foreignEvent `json:"foreign_replay,omitempty"`
}

func (record testRecording) validate() {
	if record.Schema != "amber-test-v1" || !validQualifiedName(record.Name) || record.Seed == nil || record.Arguments == nil {
		Fail("E_TEST_REPLAY: expected an amber-test-v1 recording")
	}
	switch record.Kind {
	case "test", "simulation":
		if len(record.Arguments) != 0 {
			Fail("E_TEST_REPLAY: unexpected test arguments")
		}
	case "fuzz", "property":
	default:
		Fail("E_TEST_REPLAY: unknown test kind " + record.Kind)
	}
}

type testOutcome struct {
	Name        string                    `json:"name"`
	Kind        string                    `json:"kind"`
	OK          bool                      `json:"ok"`
	Tested      uint64                    `json:"tested,omitempty"`
	Nanoseconds *int64                    `json:"duration_ns,omitempty"`
	Inputs      Arguments                 `json:"arguments,omitempty"`
	Failure     *simulationRecordingValue `json:"first_failure,omitempty"`
}

type testReport struct {
	OK      bool          `json:"ok"`
	Results []testOutcome `json:"results"`
}

func (program simulationProgram) runTests(selection testSelection) testReport {
	if selection.Replay != nil {
		result := program.replayTest(*selection.Replay)
		return testReport{OK: result.OK, Results: []testOutcome{result}}
	}
	keys := slices.SortedFunc(maps.Keys(program.tests), func(a, b string) int {
		left, right := program.tests[a], program.tests[b]
		if order := strings.Compare(left.Name, right.Name); order != 0 {
			return order
		}
		return strings.Compare(left.Kind, right.Kind)
	})
	report := testReport{OK: true, Results: []testOutcome{}}
	for _, key := range keys {
		target := program.tests[key]
		if selection.Kind == "" && target.Kind == "benchmark" ||
			selection.Kind != "" && selection.Kind != target.Kind ||
			!strings.Contains(target.Name, selection.Filter) {
			continue
		}
		result := program.runTest(target, selection.Iterations)
		report.Results = append(report.Results, result)
		report.OK = report.OK && result.OK
	}
	return report
}

func (program simulationProgram) replayTest(record testRecording) testOutcome {
	record.validate()
	target, found := program.tests[record.Kind+":"+record.Name]
	if !found {
		Fail("E_TEST_REPLAY: unknown test " + record.Name)
	}
	entry := target.Run
	if target.Kind == "simulation" {
		entry = program.entries[target.Name]
	}
	if entry == nil {
		Fail("E_TEST_REPLAY: test has no runtime entry " + record.Name)
	}
	result := testOutcome{Name: target.Name, Kind: target.Kind, Tested: 1}
	value, sim := executeSimulation(entry, record.Arguments, *record.Seed, record.Faults, record.Foreign)
	result.OK = value == true
	if !result.OK {
		result.Inputs = record.Arguments
		failure := makeRecording(value, *record.Seed, sim)
		result.Failure = &failure
	}
	return result
}

func (program simulationProgram) runTest(target TestTarget, iterations uint32) testOutcome {
	outcome := testOutcome{Name: target.Name, Kind: target.Kind, OK: true}
	switch target.Kind {
	case "property":
		if target.Inputs == "" {
			return outcome
		}
	case "simulation":
		count := program.targets[target.Name]
		result := program.sweep(target.Name, nil, seedRange{Count: count}, program.plans[target.Name])
		outcome.OK, outcome.Tested, outcome.Failure = result.OK, result.Tested, result.FirstFailure
		return outcome
	}
	cases := []Arguments{nil}
	if target.Kind == "fuzz" || target.Kind == "property" {
		cases = decodeFuzzCases(target.Inputs)
	}
	count := uint32(len(cases))
	if target.Kind == "benchmark" {
		count = iterations
		if count == 0 {
			count = 100
		}
	}
	start := time.Now()
	for index := uint32(0); index < count; index++ {
		args := cases[int(index)%len(cases)]
		value, sim := executeSimulation(target.Run, args, index, nil, nil)
		outcome.Tested++
		if target.Kind == "property" && value == true {
			Fail("E_TEST_REPLAY: generated property did not reproduce its verification counterexample")
		}
		if value != true {
			outcome.OK = false
			outcome.Inputs = args
			failure := makeRecording(value, index, sim)
			outcome.Failure = &failure
			break
		}
	}
	if target.Kind == "benchmark" {
		elapsed := time.Since(start).Nanoseconds()
		outcome.Nanoseconds = &elapsed
	}
	return outcome
}

func decodeFuzzCases(data string) []Arguments {
	var inputs [][]any
	decoder := json.NewDecoder(bytes.NewBufferString(data))
	decoder.UseNumber()
	if err := decoder.Decode(&inputs); err != nil || len(inputs) == 0 {
		Fail("E_FUZZ: invalid generated cases")
	}
	cases := make([]Arguments, len(inputs))
	for i, tuple := range inputs {
		for _, value := range tuple {
			raw, err := json.Marshal(fuzzJSONValue(value))
			if err != nil {
				Fail(err.Error())
			}
			cases[i] = append(cases[i], raw)
		}
	}
	return cases
}

func fuzzJSONValue(value any) any {
	switch current := value.(type) {
	case string:
		if integer, ok := new(big.Int).SetString(current, 10); ok {
			return json.Number(integer.String())
		}
	case []any:
		for i, item := range current {
			current[i] = fuzzJSONValue(item)
		}
	case map[string]any:
		if items, exists := current["values"]; exists {
			current["values"] = fuzzJSONValue(items)
		}
	}
	return value
}
