package main

import (
	"bytes"
	"flag"
	"fmt"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
)

func main() {
	output := flag.String("o", filepath.Join("build", executable("amber")), "path for the self-hosted compiler")
	wasm := flag.String("wasm", "", "build the self-hosted compiler for js/wasm at this path")
	verifyWasm := flag.Bool("verify-wasm", false, "run the Wasm compiler with Node and compare its self-compilation with native output")
	program := flag.String("program", "", "compile this Amber program to the path passed to -wasm")
	flag.Parse()
	if flag.NArg() != 0 || (*program != "" && *wasm == "") || (*verifyWasm && (*wasm == "" || *program != "")) {
		flag.Usage()
		os.Exit(2)
	}
	root, err := os.Getwd()
	if err == nil && *wasm != "" {
		err = build(root, *wasm, true, *program, *verifyWasm)
	} else if err == nil {
		err = bootstrap(root, *output)
	}
	if err != nil {
		fmt.Fprintln(os.Stderr, "bootstrap:", err)
		os.Exit(1)
	}
	destination := *output
	if *wasm != "" {
		destination = *wasm
	}
	fmt.Printf("Built %s. Stage 2 and stage 3 Go sources match.\n", destination)
	if *verifyWasm {
		fmt.Println("Wasm self-compilation matches native output.")
	}
}

func executable(name string) string {
	if runtime.GOOS == "windows" {
		return name + ".exe"
	}
	return name
}

func command(dir, program string, args ...string) error {
	cmd := exec.Command(program, args...)
	cmd.Dir = dir
	output, err := cmd.CombinedOutput()
	if err != nil {
		return fmt.Errorf("%s: %w\n%s", filepath.Base(program), err, output)
	}
	return nil
}

func bootstrap(root, destination string) error {
	return build(root, destination, false, "", false)
}

func build(root, destination string, wasm bool, program string, verifyWasm bool) error {
	destination, err := filepath.Abs(destination)
	if err != nil {
		return err
	}
	outDir := filepath.Dir(destination)
	if err := os.MkdirAll(outDir, 0o755); err != nil {
		return err
	}
	work, err := os.MkdirTemp(outDir, ".amber-bootstrap-")
	if err != nil {
		return err
	}
	defer os.RemoveAll(work)

	source := filepath.Join(work, "compiler.amber")
	if err := assembleCompiler(root, source); err != nil {
		return err
	}
	seed := filepath.Join(work, executable("seed"))
	first := filepath.Join(work, executable("stage1"))
	second := filepath.Join(work, executable("stage2"))
	firstGo := filepath.Join(work, "stage1.go")
	secondGo := filepath.Join(work, "stage2.go")
	thirdGo := filepath.Join(work, "stage3.go")
	if err := command(root, "go", "build", "-o", seed, "./bootstrap/seed/compiler.go"); err != nil {
		return fmt.Errorf("build seed: %w", err)
	}
	if err := command(root, seed, source, firstGo); err != nil {
		return fmt.Errorf("seed generation: %w", err)
	}
	if err := command(root, "go", "build", "-o", first, firstGo); err != nil {
		return fmt.Errorf("build stage 1: %w", err)
	}
	if err := command(root, first, source, secondGo); err != nil {
		return fmt.Errorf("stage 1 generation: %w", err)
	}
	if err := command(root, "go", "build", "-o", second, secondGo); err != nil {
		return fmt.Errorf("build stage 2: %w", err)
	}
	if err := command(root, second, source, thirdGo); err != nil {
		return fmt.Errorf("stage 2 generation: %w", err)
	}
	a, err := os.ReadFile(secondGo)
	if err != nil {
		return err
	}
	b, err := os.ReadFile(thirdGo)
	if err != nil {
		return err
	}
	if !bytes.Equal(a, b) {
		return fmt.Errorf("Go output changed between stage 2 and stage 3")
	}
	if wasm {
		target := secondGo
		if program != "" {
			target = filepath.Join(work, "program.go")
			if err := command(root, second, program, target); err != nil {
				return fmt.Errorf("compile program: %w", err)
			}
		}
		artifact := filepath.Join(work, "amber.wasm")
		cmd := exec.Command("go", "build", "-trimpath", "-o", artifact, target)
		cmd.Dir = root
		cmd.Env = append(cmd.Environ(), "GOOS=js", "GOARCH=wasm", "CGO_ENABLED=0")
		if output, err := cmd.CombinedOutput(); err != nil {
			return fmt.Errorf("build js/wasm: %w\n%s", err, output)
		}
		if verifyWasm {
			output, err := exec.Command("go", "env", "GOROOT").Output()
			if err != nil {
				return fmt.Errorf("locate Wasm runtime: %w", err)
			}
			host := filepath.Join(string(bytes.TrimSpace(output)), "lib", "wasm", "wasm_exec.js")
			if err := command(root, "node", "bootstrap/verify-wasm.mjs", host, artifact, source, thirdGo); err != nil {
				return fmt.Errorf("verify Wasm self-compilation: %w", err)
			}
		}
		return os.Rename(artifact, destination)
	}
	return os.Rename(second, destination)
}

func assembleCompiler(root, destination string) error {
	dir := filepath.Join(root, "compiler")
	entry := filepath.Join(dir, "compiler.amber")
	var source bytes.Buffer
	appendFile := func(path string) error {
		part, err := os.ReadFile(path)
		if err != nil {
			return fmt.Errorf("read compiler source: %w", err)
		}
		source.Write(part)
		source.WriteByte('\n')
		return nil
	}
	if err := appendFile(entry); err != nil {
		return err
	}
	if err := filepath.WalkDir(dir, func(path string, item fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if path != entry && item.Type().IsRegular() && filepath.Ext(path) == ".amber" {
			return appendFile(path)
		}
		return nil
	}); err != nil {
		return err
	}
	return os.WriteFile(destination, source.Bytes(), 0o600)
}
