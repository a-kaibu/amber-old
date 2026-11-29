//go:build !js || !wasm

package runtime

import (
	"encoding/json"
	"fmt"
	"os"
)

// HandleContractAnalysis dispatches Amber's contract analysis commands.
func HandleContractAnalysis(compare, analyze func(String, String) String) bool {
	args := os.Args[1:]
	if len(args) > 0 && args[0] == "--json" {
		args = args[1:]
	}
	if len(args) == 0 {
		return false
	}
	switch args[0] {
	case "compare":
		runEntry(func() { compareCommand(args, compare) })
	case "spec-check":
		runEntry(func() {
			if len(args) < 2 || len(args) > 3 {
				Fail("usage: amber spec-check PROJECT [FUNCTION]")
			}
			var function string
			if len(args) == 3 {
				function = args[2]
			}
			fmt.Println(analyze(load(args[1]), function))
		})
	default:
		return false
	}
	return true
}

func compareCommand(args []string, compare func(String, String) String) {
	if len(args) != 3 {
		Fail("usage: amber compare CURRENT PREVIOUS")
	}
	result := compare(load(args[1]), load(args[2]))
	var decoded struct {
		Compatible bool `json:"compatible"`
	}
	if err := json.Unmarshal([]byte(result), &decoded); err != nil {
		Fail(fmt.Sprintf("invalid compatibility report: %v", err))
	}
	fmt.Println(result)
	if !decoded.Compatible {
		os.Exit(1)
	}
}
