package runtime

import (
	"fmt"
	"maps"
	"slices"
)

// The target table contains only Bool entries. A nonzero count identifies a
// simulation declaration and supplies the number of seeds it asks to test.
type simulationProgram struct {
	entries    map[string]SimulationEntry
	targets    map[string]uint64
	plans      map[string]*faultPlan
	faultAware bool
	tests      map[string]TestTarget
}

type seedRange struct {
	Start uint64 `json:"start"`
	Count uint64 `json:"count"`
}

func (span seedRange) valid() bool {
	const limit = uint64(1) << 32
	return span.Start < limit && span.Count > 0 && span.Count <= limit-span.Start
}

type sweepResult struct {
	OK           bool                      `json:"ok"`
	Tested       uint64                    `json:"tested"`
	FirstFailure *simulationRecordingValue `json:"first_failure,omitempty"`
}

type scenarioResults struct {
	OK        bool                   `json:"ok"`
	Failed    string                 `json:"failed,omitempty"`
	Scenarios map[string]sweepResult `json:"scenarios"`
}

func (program simulationProgram) sweep(name string, args Arguments, span seedRange, faults *faultPlan) sweepResult {
	if !span.valid() {
		Fail("E_INPUT: sweep seed range must be nonempty and stay within unsigned 32-bit values")
	}
	fn, found := program.entries[name]
	_, boolean := program.targets[name]
	if !found || !boolean {
		Fail("E_INPUT: a sweep scenario must be a runnable function returning Bool")
	}
	for offset := uint64(0); offset < span.Count; offset++ {
		seed := uint32(span.Start + offset)
		value, sim := executeSimulation(fn, args, seed, faults, nil)
		switch result := value.(type) {
		case bool:
			if !result {
				record := makeRecording(false, seed, sim)
				return sweepResult{Tested: offset + 1, FirstFailure: &record}
			}
		default:
			Fail(fmt.Sprintf("E_INPUT: %q returned %T instead of Bool", name, value))
		}
	}
	return sweepResult{OK: true, Tested: span.Count}
}

func (program simulationProgram) simulate(name string) any {
	if name != "" {
		count := program.targets[name]
		if count == 0 {
			return Fail(fmt.Sprintf("E_SIMULATION: unknown simulation %q", name))
		}
		return program.sweep(name, nil, seedRange{Count: count}, program.plans[name])
	}

	report := scenarioResults{OK: true, Scenarios: make(map[string]sweepResult)}
	for _, target := range slices.Sorted(maps.Keys(program.targets)) {
		if count := program.targets[target]; count != 0 {
			result := program.sweep(target, nil, seedRange{Count: count}, program.plans[target])
			report.Scenarios[target] = result
			if !result.OK {
				report.OK = false
				report.Failed = target
				break
			}
		}
	}
	return report
}
