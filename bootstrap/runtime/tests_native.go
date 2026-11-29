//go:build !js || !wasm

package runtime

import (
	"encoding/json"
	"fmt"
	"os"
	"path/filepath"
	goruntime "runtime"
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
		parseSimulationFlags(flags, args[1:])
		switch *kind {
		case "", "test", "property", "simulation", "fuzz":
			selection.Kind = *kind
		default:
			Fail("E_INPUT: unknown test kind " + *kind)
		}
	}
	selection.Filter = *filter
	code := compile(loadWithTests(args[0]), selection.Kind+"\n"+selection.Filter)
	output := executeCompiledSimulation(code, simulationInvocation{Tests: &selection})
	var report testReport
	if err := json.Unmarshal(output, &report); err != nil {
		Fail(fmt.Sprintf("could not decode test report: %v", err))
	}
	fmt.Print(string(output))
	return report.OK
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
