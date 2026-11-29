//go:build !js || !wasm

package runtime

import (
	"encoding/json"
	"fmt"
	"math/big"
	"os"
	"strconv"
	"strings"
)

func standaloneSimulation(program simulationProgram) bool {
	args := os.Args[1:]
	if len(args) == 0 {
		return false
	}
	_, known := program.entries[args[0]]
	if !known && !strings.HasPrefix(args[0], "-") {
		return false
	}
	runEntry(func() {
		flags := simulationFlags("simulation")
		rawSeed := flags.String("seed", strconv.Itoa(defaultSimulationSeed), "unsigned 32-bit seed")
		faults := flags.String("faults", "", "JSON fault plan")
		writes := flags.String("fail-writes", "", "comma-separated failed write call numbers")
		if err := flags.Parse(args); err != nil {
			Fail(err.Error())
		}
		if flags.NArg() == 0 {
			Fail("usage: PROGRAM [-seed N] [-faults JSON] FUNCTION [ARGUMENTS...]")
		}
		parsed, err := strconv.ParseUint(*rawSeed, 10, 32)
		if err != nil {
			Fail("E_INPUT: seed must be an unsigned 32-bit integer")
		}
		seed := uint32(parsed)
		if *faults != "" && *writes != "" {
			Fail("E_FAULT_PLAN: specify one fault plan")
		}
		plan := standaloneFaults(*faults, *writes)
		values := make(Arguments, 0, flags.NArg()-1)
		for _, raw := range flags.Args()[1:] {
			values = append(values, standaloneArgument(raw))
		}
		request := simulationInvocation{Function: flags.Arg(0), Args: values, Seed: &seed, Trace: true, Faults: plan}
		fmt.Print(simulationJSON(program.invoke(request)))
	})
	return true
}

func standaloneFaults(raw, writes string) *faultPlan {
	if raw != "" {
		return parseFaultPlan(raw)
	}
	if writes == "" {
		return nil
	}
	var normalized []string
	for _, call := range strings.Split(writes, ",") {
		value, err := strconv.ParseUint(strings.TrimSpace(call), 10, 32)
		if err != nil {
			Fail("E_FAULT_PLAN: invalid failed write call number")
		}
		normalized = append(normalized, strconv.FormatUint(value, 10))
	}
	return parseFaultPlan("[" + strings.Join(normalized, ",") + "]")
}

func standaloneArgument(raw string) json.RawMessage {
	if json.Valid([]byte(raw)) {
		return json.RawMessage(raw)
	}
	if integer, ok := new(big.Int).SetString(raw, 10); ok {
		return json.RawMessage(integer.String())
	}
	encoded, err := json.Marshal(raw)
	if err != nil {
		Fail(err.Error())
	}
	return encoded
}
