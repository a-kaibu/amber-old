//go:build !js || !wasm

package runtime

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

func checkSimulations(compile func(String) String, mode string, args []string) bool {
	flags := simulationFlags(mode)
	record := flags.String("record", "", "save the first failed run")
	request := simulationInvocation{}
	if mode == "sweep" {
		if len(args) < 2 {
			Fail("usage: amber sweep PROJECT FUNCTION [--args JSON] [--start-seed N] [--seeds N] [--faults JSON] [--record FILE]")
		}
		raw := flags.String("args", "[]", "JSON argument array")
		start := flags.Uint64("start-seed", 0, "first seed to run")
		count := flags.Uint64("seeds", 100, "number of seeds")
		faults := flags.String("faults", "{}", "JSON fault plan")
		parseSimulationFlags(flags, args[2:])
		span := seedRange{Start: *start, Count: *count}
		if !span.valid() {
			Fail("E_INPUT: sweep seed range must be nonempty and stay within unsigned 32-bit values")
		}
		request.Function = args[1]
		request.Args = decodeSimulationArguments(*raw)
		request.Sweep = &span
		request.Faults = parseFaultPlan(*faults)
	} else {
		if len(args) == 0 {
			Fail("usage: amber simulate PROJECT [NAME] [--record FILE]")
		}
		options := args[1:]
		if len(options) > 0 && !strings.HasPrefix(options[0], "-") {
			request.Function = options[0]
			options = options[1:]
		}
		parseSimulationFlags(flags, options)
		request.Simulate = true
	}
	var output []byte
	if request.Simulate {
		output = executeCompiledSimulation(compile(loadWithTests(args[0])), request)
	} else {
		output = executeSimulationProgram(compile, args[0], request)
	}
	var report struct {
		OK           bool            `json:"ok"`
		Failed       string          `json:"failed"`
		FirstFailure json.RawMessage `json:"first_failure"`
		Scenarios    map[string]struct {
			FirstFailure json.RawMessage `json:"first_failure"`
		} `json:"scenarios"`
	}
	if err := json.Unmarshal(output, &report); err != nil {
		Fail(fmt.Sprintf("could not decode simulation result: %v", err))
	}
	if !report.OK && *record != "" {
		failure := report.FirstFailure
		if report.Failed != "" {
			failure = report.Scenarios[report.Failed].FirstFailure
		}
		if len(failure) == 0 {
			Fail("simulation returned no failure to record")
		}
		writeSimulationRecord(*record, failure)
	}
	fmt.Print(string(output))
	return report.OK
}

func writeSimulationRecord(path string, data []byte) {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		Fail(err.Error())
	}
	file, err := os.CreateTemp(dir, ".amber-replay-")
	if err != nil {
		Fail(err.Error())
	}
	defer os.Remove(file.Name())
	_, writeErr := file.Write(append(data, '\n'))
	closeErr := file.Close()
	if writeErr != nil {
		Fail(writeErr.Error())
	}
	if closeErr != nil {
		Fail(closeErr.Error())
	}
	if err := os.Rename(file.Name(), path); err != nil {
		Fail(err.Error())
	}
}
