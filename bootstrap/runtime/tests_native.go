//go:build !js || !wasm

package runtime

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	goruntime "runtime"
	"strings"
)

func HandleTests(build func(String) String, compile func(String, String) String) bool {
	if len(os.Args) < 2 {
		return false
	}
	mode, args := os.Args[1], os.Args[2:]
	switch mode {
	case "test", "bench":
		ok := false
		runEntry(func() { ok = runTestCommand(compile, mode, args) })
		if !ok {
			os.Exit(1)
		}
	case "build":
		runEntry(func() { buildCommand(build, args) })
	default:
		return false
	}
	return true
}

func runTestCommand(compile func(String, String) String, mode string, args []string) bool {
	if len(args) == 0 {
		Fail("usage: amber test PROJECT [--filter NAME] [--kind KIND]")
	}
	flags := simulationFlags(mode)
	filter := flags.String("filter", "", "match a test name")
	selection := testSelection{}
	var record, replay string
	if mode == "bench" {
		selection.Kind = "benchmark"
		iterations := flags.Uint64("iterations", 100, "number of benchmark iterations")
		parseSimulationFlags(flags, args[1:])
		if *iterations == 0 || *iterations > 1<<32-1 {
			Fail("E_INPUT: iterations must be a positive unsigned 32-bit integer")
		}
		selection.Iterations = uint32(*iterations)
	} else {
		kind := flags.String("kind", "", "test, property, simulation or fuzz")
		flags.StringVar(&record, "record", "", "save the first failing test input")
		flags.StringVar(&replay, "replay", "", "run one recorded test input")
		parseSimulationFlags(flags, args[1:])
		switch *kind {
		case "", "test", "property", "simulation", "fuzz":
			selection.Kind = *kind
		default:
			Fail("E_INPUT: unknown test kind " + *kind)
		}
	}
	selection.Filter = *filter
	if strings.ContainsRune(selection.Filter, '\n') {
		Fail("E_INPUT: test filter must be one line")
	}
	selector := selection.Kind + "\n" + selection.Filter
	if record != "" {
		selector += "\nrecord"
	}
	if replay != "" {
		if record != "" || selection.Kind != "" || selection.Filter != "" {
			Fail("E_TEST_REPLAY: --replay cannot be combined with --record, --kind or --filter")
		}
		selection.Replay = readTestRecording(replay)
		selector = selection.Replay.Kind + "\n" + selection.Replay.Name + "\nreplay"
	}
	code := compile(loadWithTests(args[0]), selector)
	report, output := executeTests(code, selection)
	if record != "" && !report.OK {
		for _, result := range report.Results {
			if result.Failure != nil {
				writeTestRecording(record, result)
				break
			}
		}
	}
	fmt.Print(string(output))
	return report.OK
}

func executeTests(code string, selection testSelection) (testReport, []byte) {
	output := executeCompiledSimulation(code, simulationInvocation{Tests: &selection})
	var report testReport
	decoder := json.NewDecoder(bytes.NewReader(output))
	decoder.UseNumber()
	if err := decoder.Decode(&report); err != nil {
		Fail(fmt.Sprintf("could not decode test report: %v", err))
	}
	return report, output
}

func readTestRecording(path string) *testRecording {
	data, err := os.ReadFile(path)
	if err != nil {
		Fail(err.Error())
	}
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.DisallowUnknownFields()
	var record testRecording
	var extra any
	if decoder.Decode(&record) != nil || decoder.Decode(&extra) != io.EOF {
		Fail("E_TEST_REPLAY: expected an amber-test-v1 recording")
	}
	record.validate()
	return &record
}

func writeTestRecording(path string, result testOutcome) {
	args := result.Inputs
	if args == nil {
		args = Arguments{}
	}
	value := testRecording{
		Schema: "amber-test-v1", Name: result.Name, Kind: result.Kind, Arguments: args,
		Seed: &result.Failure.Seed, Faults: result.Failure.Faults,
	}
	if trace := foreignRecording(result.Failure.Trace); len(*trace) != 0 {
		value.Foreign = trace
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		Fail(err.Error())
	}
	if err := atomicWrite(path, []byte(simulationJSON(value)), 0o600); err != nil {
		Fail(err.Error())
	}
}

func buildCommand(compile func(String) String, args []string) {
	if len(args) == 0 {
		Fail("usage: amber build PROJECT [-o FILE]")
	}
	flags := simulationFlags("build")
	name := "amber-program"
	if goruntime.GOOS == "windows" {
		name += ".exe"
	}
	output := flags.String("o", filepath.Join("build", name), "executable output")
	parseSimulationFlags(flags, args[1:])
	code := compile(load(args[0]))
	dir := filepath.Dir(*output)
	if err := os.MkdirAll(dir, 0o755); err != nil {
		Fail(err.Error())
	}
	work, err := os.MkdirTemp(dir, ".amber-build-")
	if err != nil {
		Fail(err.Error())
	}
	defer os.RemoveAll(work)
	artifact := buildGenerated(work, code)
	if err := os.Rename(artifact, *output); err != nil {
		Fail(err.Error())
	}
	fmt.Println(*output)
}
