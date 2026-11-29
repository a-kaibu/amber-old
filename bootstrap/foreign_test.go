package main

import (
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func foreignWorkflow(t *testing.T, root, compiler string, invoke func(*testing.T, string, ...string)) {
	t.Run("checked Go bindings preserve ABI contracts and replay", func(t *testing.T) {
		project := filepath.Join(root, "examples", "billing")
		invoke(t, "", "check", project)
		work := t.TempDir()
		const fullMask = `18446744073709551615`
		trace := func(value string) string {
			return `{"result":` + value + `,"seed":7,"trace":[{"call":"adapter.count_flags","arguments":[` + fullMask + `],"value":` + value + `}]}`
		}
		capture := func(expected string, args ...string) {
			t.Helper()
			cmd := exec.Command(compiler, args...)
			cmd.Dir = root
			out, err := cmd.CombinedOutput()
			if err != nil || strings.TrimSpace(string(out)) != expected {
				t.Fatalf("amber %v returned %v\n%s\nexpected %s", args, err, out, expected)
			}
		}
		arguments := []string{"run", project, "adapter.count_flags", "--args", "[" + fullMask + "]", "--seed", "7"}
		capture(trace("64"), arguments...)
		record := filepath.Join(work, "foreign.json")
		// A different, valid host value proves that replay supplies the result.
		validReplay := trace("1")
		writeFile(t, record, validReplay)
		capture(validReplay, append(arguments, "--replay", record)...)
		writeFile(t, record, trace("0"))
		invoke(t, "E_FOREIGN_POSTCONDITION", append(arguments, "--replay", record)...)
		writeFile(t, record, strings.Replace(trace("64"), fullMask, "7", 1))
		invoke(t, "E_FOREIGN_REPLAY: arguments differ", append(arguments, "--replay", record)...)
		writeFile(t, record, `{"result":64,"seed":7,"trace":[]}`)
		invoke(t, "E_FOREIGN_REPLAY: missing recorded call", append(arguments, "--replay", record)...)
		invoke(t, "E_FOREIGN_RANGE", "run", project, "adapter.count_flags", "--args", "[-1]")

		source := filepath.Join(work, "adapter.amber")
		adapter := readFile(t, filepath.Join(project, "adapter.amber"))
		writeFile(t, source, strings.Replace(adapter, "mask: FlagMask as uint64", "mask: Int as uint64", 1))
		invoke(t, "E_FOREIGN_RANGE", "check", source)
		writeFile(t, source, strings.Replace(adapter, "ensures (result == 0) == (mask == 0);", "ensures result == -1;", 1))
		invoke(t, "E_FOREIGN_CONTRACT", "check", source)
		writeFile(t, source, strings.Replace(adapter, "-> Bool effects {Foreign}", "-> Bool effects {}", 1))
		invoke(t, "E_EFFECT: operation requires the Foreign effect", "check", source)
	})
}
