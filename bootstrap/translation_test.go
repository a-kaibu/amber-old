package main

import (
	"path/filepath"
	"strings"
	"testing"
)

func translationWorkflow(t *testing.T, root string, invoke func(*testing.T, string, ...string)) {
	t.Run("Go validation proves scalar equivalence and preconditions", func(t *testing.T) {
		project := filepath.Join(root, "examples", "certified")
		generated := filepath.Join(t.TempDir(), "ledger.go")
		invoke(t, "", project, generated)
		original := readFile(t, generated)
		invoke(t, "", "validate-go", project, generated, "--strict")

		const body = "return amber.Sub(a_balance, a_amount)"
		equivalent := "remaining := amber.Sub(a_balance, a_amount)\nreturn amber.Add(remaining, amber.Integer(\"0\"))"
		writeFile(t, generated, strings.Replace(original, body, equivalent, 1))
		invoke(t, "", "validate-go", project, generated, "--strict")
		writeFile(t, generated, strings.Replace(original, body, "return amber.Add(a_balance, a_amount)", 1))
		invoke(t, "E_GO_EQUIVALENCE", "validate-go", project, generated, "--strict")
		writeFile(t, generated, strings.Replace(original, "amber.CheckArity(values, 2)", "amber.CheckArity(values, 1)", 1))
		invoke(t, "E_GO_LAYOUT", "validate-go", project, generated)
	})
}
