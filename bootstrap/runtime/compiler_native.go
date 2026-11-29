//go:build !js || !wasm

package runtime

import (
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"strings"
	"time"
)

// Solve submits SMT-LIB supplied by the Amber verifier.
func Solve(query String) String {
	ctx, cancel := context.WithTimeout(context.Background(), 8*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, "z3", "-in", "-smt2")
	cmd.Stdin = strings.NewReader(query)
	output, err := cmd.CombinedOutput()
	if ctx.Err() != nil {
		return Fail("SMT solver timed out")
	}
	if err != nil {
		return Fail(fmt.Sprintf("SMT solver failed: %v\n%s", err, output))
	}
	return string(output)
}

// CompilerMain handles process I/O for the Amber compiler. Amber owns the
// baseline format, the comparison, compilation, and package generation.
func CompilerMain(compile, snapshot func(String) String, gate, emitPackage func(String, String) String, extensions ...func(String, String) String) {
	switch {
	case len(os.Args) == 3 && os.Args[1] == "check":
		runEntry(func() {
			validateGenerated(compile(load(os.Args[2])))
			fmt.Println("Amber source checked")
		})
	case len(os.Args) == 4 && os.Args[1] == "snapshot":
		runEntry(func() {
			save(os.Args[3], snapshot(loadWithTests(os.Args[2])))
		})
	case (len(os.Args) == 4 || len(os.Args) == 5) && os.Args[1] == "gate":
		runEntry(func() {
			code := validateGate(compile, gate, loadWithTests(os.Args[2]), load(os.Args[3]))
			if len(os.Args) == 5 {
				save(os.Args[4], code)
			}
			fmt.Println("Amber gate passed")
		})
	case len(os.Args) == 5 && os.Args[1] == "package":
		runEntry(func() {
			code := emitPackage(load(os.Args[2]), os.Args[3])
			validateGenerated(code)
			save(os.Args[4], code)
		})
	case len(os.Args) == 4 && os.Args[1] == "eval" && len(extensions) > 0:
		runEntry(func() { fmt.Print(extensions[0](load(os.Args[2]), os.Args[3])) })
	case len(os.Args) >= 2 && os.Args[1] == "patch" && len(extensions) > 1:
		runEntry(func() { patchCommand(compile, gate, extensions[1], os.Args[2:]) })
	case len(os.Args) == 4 && os.Args[1] == "emit-ir" && len(extensions) > 2:
		runEntry(func() { save(os.Args[3], extensions[2](load(os.Args[2]), "")) })
	case len(os.Args) == 3 && os.Args[1] == "protocols" && len(extensions) > 3:
		runEntry(func() { fmt.Print(extensions[3](load(os.Args[2]), "")) })
	case len(os.Args) >= 2 && os.Args[1] == "validate-go" && len(extensions) > 4:
		runEntry(func() { validateGoCommand(compile, extensions[4], os.Args[2:]) })
	default:
		Main(compile)
	}
}

func validateGate(compile func(String) String, gate func(String, String) String, testSource, approved string) string {
	code := gate(testSource, approved)
	if strings.ContainsRune(testSource, 28) {
		report, output := executeTests(code, testSelection{})
		if !report.OK {
			Fail("E_GATE_TEST: approved tests failed\n" + strings.TrimSpace(string(output)))
		}
		modules := strings.Split(testSource, "\x1d")
		for i, module := range modules {
			modules[i], _, _ = strings.Cut(module, "\x1c")
		}
		code = compile(strings.Join(modules, "\x1d"))
	}
	validateGenerated(code)
	return code
}

func loadWithTests(path string) string {
	input, err := readProjectInput(path, true)
	if err != nil {
		return Fail(err.Error())
	}
	return string(input)
}

func Main(entry func(String) String) {
	runEntry(func() {
		switch len(os.Args) {
		case 1:
			input, err := io.ReadAll(os.Stdin)
			if err != nil {
				Fail(err.Error())
			}
			if _, err := io.WriteString(os.Stdout, entry(string(input))); err != nil {
				Fail(err.Error())
			}
		case 3:
			save(os.Args[2], entry(load(os.Args[1])))
		default:
			Fail("usage: PROGRAM [INPUT OUTPUT]")
		}
	})
}
