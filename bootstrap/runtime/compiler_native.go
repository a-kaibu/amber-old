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
func CompilerMain(compile, snapshot func(String) String, gate, emitPackage func(String, String) String, evaluate ...func(String, String) String) {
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
			testSource := loadWithTests(os.Args[2])
			code := gate(testSource, load(os.Args[3]))
			prod := load(os.Args[2])
			if strings.ContainsRune(testSource, 28) {
				code = compile(prod)
			}
			validateGenerated(code)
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
	case len(os.Args) == 4 && os.Args[1] == "eval" && len(evaluate) == 1:
		runEntry(func() { fmt.Print(evaluate[0](load(os.Args[2]), os.Args[3])) })
	default:
		Main(compile)
	}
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
