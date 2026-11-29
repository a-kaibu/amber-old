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
	if len(os.Args) < 2 || os.Args[1] != "run" {
		return false
	}
	runEntry(func() { fmt.Print(runSimulation(compile, os.Args[2:])) })
	return true
}

func runSimulation(compile func(String) String, args []string) string {
	if len(args) < 2 {
		return Fail("usage: amber run PROJECT FUNCTION [--args JSON] [--seed UINT32] [--replay FILE]")
	}
	options := flag.NewFlagSet("run", flag.ContinueOnError)
	options.SetOutput(io.Discard)
	rawArgs := options.String("args", "[]", "JSON argument array")
	seed := options.String("seed", "", "unsigned 32-bit seed")
	var replay string
	options.StringVar(&replay, "replay", "", "run recording to replay")
	options.StringVar(&replay, "foreign-trace", "", "alias for replay")
	if err := options.Parse(args[2:]); err != nil {
		return Fail(err.Error())
	}
	if options.NArg() != 0 {
		return Fail("unexpected argument: " + options.Arg(0))
	}

	invocation := simulationInvocation{Function: args[1], Trace: true}
	if err := json.Unmarshal([]byte(*rawArgs), &invocation.Args); err != nil || invocation.Args == nil {
		return Fail("E_INPUT: expected a JSON array of arguments")
	}
	value := uint32(defaultSimulationSeed)
	var recording map[string]any
	if replay != "" {
		data, err := os.ReadFile(replay)
		if err != nil {
			return Fail(err.Error())
		}
		recording, value = simulationRecording(data)
	}
	options.Visit(func(option *flag.Flag) {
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
	input, err := json.Marshal(invocation)
	if err != nil {
		return Fail(err.Error())
	}
	code := compile(load(args[0]))
	dir, err := os.MkdirTemp("", "amber-run-")
	if err != nil {
		return Fail(err.Error())
	}
	defer os.RemoveAll(dir)
	cmd := exec.Command(buildGenerated(dir, code))
	cmd.Stdin = bytes.NewReader(input)
	output, err := cmd.CombinedOutput()
	if err != nil {
		return Fail(fmt.Sprintf("run failed: %v\n%s", err, strings.TrimSpace(string(output))))
	}
	if replay != "" {
		actual, _ := simulationRecording(output)
		if !reflect.DeepEqual(actual, recording) {
			return Fail("E_REPLAY: evaluation differs from the recorded result or effect trace")
		}
	}
	return string(output)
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
