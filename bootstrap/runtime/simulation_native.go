//go:build !js || !wasm

package runtime

import (
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"reflect"
	"strconv"
	"strings"
)

func HandleSimulation(compile func(String) String) bool {
	if len(os.Args) < 2 {
		return false
	}
	mode, args := os.Args[1], os.Args[2:]
	switch mode {
	case "run":
		runEntry(func() { fmt.Print(runSimulation(compile, args)) })
	case "sweep", "simulate":
		ok := false
		runEntry(func() { ok = checkSimulations(compile, mode, args) })
		if !ok {
			os.Exit(1)
		}
	default:
		return false
	}
	return true
}

func simulationFlags(name string) *flag.FlagSet {
	flags := flag.NewFlagSet(name, flag.ContinueOnError)
	flags.SetOutput(io.Discard)
	return flags
}

func parseSimulationFlags(options *flag.FlagSet, args []string) {
	if err := options.Parse(args); err != nil {
		Fail(err.Error())
	}
	if options.NArg() != 0 {
		Fail("unexpected argument: " + options.Arg(0))
	}
}

func decodeSimulationArguments(raw string) Arguments {
	var args Arguments
	if err := json.Unmarshal([]byte(raw), &args); err != nil || args == nil {
		Fail("E_INPUT: expected a JSON array of arguments")
	}
	return args
}

func runSimulation(compile func(String) String, args []string) string {
	if len(args) < 2 {
		return Fail("usage: amber run PROJECT FUNCTION [--args JSON] [--seed UINT32] [--faults JSON] [--replay FILE] [--tests]")
	}
	options := simulationFlags("run")
	rawArgs := options.String("args", "[]", "JSON argument array")
	seed := options.String("seed", "", "unsigned 32-bit seed")
	faults := options.String("faults", "{}", "JSON fault plan")
	includeTests := options.Bool("tests", false, "include test-file simulations")
	var replay string
	options.StringVar(&replay, "replay", "", "run recording to replay")
	options.StringVar(&replay, "foreign-trace", "", "alias for replay")
	parseSimulationFlags(options, args[2:])

	invocation := simulationInvocation{Function: args[1], Trace: true, Args: decodeSimulationArguments(*rawArgs)}
	value := uint32(defaultSimulationSeed)
	var recording map[string]any
	if replay != "" {
		data, err := os.ReadFile(replay)
		if err != nil {
			return Fail(err.Error())
		}
		recording, value = simulationRecording(data)
		invocation.Foreign = foreignRecording(recording["trace"])
		if plan, found := recording["faults"]; found {
			raw, err := json.Marshal(plan)
			if err != nil {
				return Fail(err.Error())
			}
			invocation.Faults = parseFaultPlan(string(raw))
		}
	}
	options.Visit(func(option *flag.Flag) {
		if option.Name == "faults" {
			invocation.Faults = parseFaultPlan(*faults)
		}
		if option.Name != "seed" {
			return
		}
		parsed, err := strconv.ParseUint(*seed, 10, 32)
		if err != nil {
			Fail("E_INPUT: seed must be an unsigned 32-bit integer")
		}
		value = uint32(parsed)
	})
	invocation.Seed = &value
	loadSource := load
	if *includeTests {
		loadSource = loadWithTests
	}
	output := executeCompiledSimulation(compile(loadSource(args[0])), invocation)
	if replay != "" {
		actual, _ := simulationRecording(output)
		if !reflect.DeepEqual(actual, recording) {
			return Fail("E_REPLAY: evaluation differs from the recorded result or effect trace")
		}
	}
	return string(output)
}

func parseFaultPlan(raw string) *faultPlan {
	var plan faultPlan
	if err := json.Unmarshal([]byte(raw), &plan); err != nil {
		Fail(err.Error())
	}
	if !plan.nonempty() {
		return nil
	}
	return &plan
}

func executeSimulationProgram(compile func(String) String, path string, invocation simulationInvocation) []byte {
	return executeCompiledSimulation(compile(load(path)), invocation)
}

func executeCompiledSimulation(code string, invocation simulationInvocation) []byte {
	input, err := json.Marshal(invocation)
	if err != nil {
		Fail(err.Error())
	}
	dir, err := os.MkdirTemp("", "amber-run-")
	if err != nil {
		Fail(err.Error())
	}
	defer os.RemoveAll(dir)
	cmd := exec.Command(buildGenerated(dir, code))
	cmd.Stdin = bytes.NewReader(input)
	output, err := cmd.CombinedOutput()
	if err != nil {
		Fail(fmt.Sprintf("run failed: %v\n%s", err, strings.TrimSpace(string(output))))
	}
	return output
}

func simulationRecording(data []byte) (map[string]any, uint32) {
	var recording map[string]any
	decoder := json.NewDecoder(bytes.NewReader(data))
	decoder.UseNumber()
	if err := decoder.Decode(&recording); err != nil {
		Fail("E_REPLAY: expected a run recording")
	}
	var extra any
	if decoder.Decode(&extra) != io.EOF {
		Fail("E_REPLAY: expected one run recording")
	}
	seed, hasSeed := recording["seed"].(json.Number)
	_, hasResult := recording["result"]
	trace, hasTrace := recording["trace"].([]any)
	value, err := seed.Int64()
	if !hasSeed || err != nil || value < 0 || value > 4294967295 || !hasResult || !hasTrace {
		Fail("E_REPLAY: expected a run recording with seed, result, and trace")
	}
	for _, item := range trace {
		event, _ := item.(map[string]any)
		if _, ok := event["call"].(string); !ok {
			Fail("E_REPLAY: invalid effect event")
		}
	}
	return recording, uint32(value)
}
