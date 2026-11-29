package main

import (
	"bytes"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func TestSelfHost(t *testing.T) {
	root, err := filepath.Abs("..")
	if err != nil {
		t.Fatal(err)
	}
	work := t.TempDir()
	compiler := filepath.Join(work, executable("amber"))
	if err := bootstrap(root, compiler); err != nil {
		t.Fatal(err)
	}

	t.Run("compile and execute an Amber program", func(t *testing.T) {
		source := filepath.Join(root, "examples", "bootstrap", "receipt.amber")
		generated := filepath.Join(work, "receipt.go")
		if err := command(root, compiler, source, generated); err != nil {
			t.Fatal(err)
		}
		binary := filepath.Join(work, executable("receipt"))
		if err := command(root, "go", "build", "-o", binary, generated); err != nil {
			t.Fatal(err)
		}
		run := exec.Command(binary)
		run.Stdin = strings.NewReader("balance=")
		output, err := run.CombinedOutput()
		if err != nil || string(output) != "balance=75" {
			t.Fatalf("output %q, error %v", output, err)
		}
	})

	t.Run("reject unsupported contracts before emitting code", func(t *testing.T) {
		source := `module demo layer core;
fn main(source: String) -> String effects {} ensures true; { return source; }`
		cmd := exec.Command(compiler)
		cmd.Stdin = strings.NewReader(source)
		var stdout, stderr bytes.Buffer
		cmd.Stdout = &stdout
		cmd.Stderr = &stderr
		if err := cmd.Run(); err == nil || stdout.Len() > 0 ||
			!strings.Contains(stderr.String(), `expected "{", found "ensures"`) {
			t.Fatalf("stdout %q, stderr %q, error %v", stdout.String(), stderr.String(), err)
		}
	})

	t.Run("preserve integer precision, evaluation order, and string escapes", func(t *testing.T) {
		source := `module arithmetic layer core;
fn main(input: String) -> String effects {} {
    let value = (100000000000000000000000000000000 + 2) * 3 - 5;
    if value == 300000000000000000000000000000001 || text.fail("must short circuit") == "" {
        return text.concat(input, "\u00e9\n");
    }
    return "unreachable";
}`
		generated := filepath.Join(work, "arithmetic.go")
		cmd := exec.Command(compiler)
		cmd.Stdin = strings.NewReader(source)
		output, err := cmd.Output()
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(generated, output, 0o600); err != nil {
			t.Fatal(err)
		}
		binary := filepath.Join(work, executable("arithmetic"))
		if err := command(root, "go", "build", "-o", binary, generated); err != nil {
			t.Fatal(err)
		}
		run := exec.Command(binary)
		run.Stdin = strings.NewReader("value=")
		result, err := run.CombinedOutput()
		if err != nil || string(result) != "value=é\n" {
			t.Fatalf("output %q, error %v", result, err)
		}
	})
}
