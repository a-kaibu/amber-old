package runtime

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"math/big"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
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

type CheckedEntry func([]json.RawMessage) any
type Arguments = []json.RawMessage

func ContractError() error { return fmt.Errorf("argument violates refinement or precondition") }

// Storage is an in-memory integer map shared by Go callers.
type Storage struct {
	mu    sync.Mutex
	state StorageState
}

func NewStorage() *Storage { return &Storage{} }

func (s *Storage) Load(key Int) Int {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.state.Load(key)
}

func (s *Storage) Save(key, value Int) Bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.state.Save(key, value)
}

// WithStorage holds the lock through precondition evaluation and execution.
func WithStorage[T any](s *Storage, entry func(*StorageState) (T, error)) (T, error) {
	if s == nil {
		var zero T
		return zero, ContractError()
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	return entry(&s.state)
}

// StorageState is a per-invocation view. Generated functions use it while the
// enclosing Go wrapper holds the lock, or when running with private CLI state.
type StorageState struct{ entries map[string]Int }

func (s *StorageState) Load(key Int) Int {
	if value, ok := s.entries[key.String()]; ok {
		return new(big.Int).Set(value)
	}
	return new(big.Int)
}

func (s *StorageState) Save(key, value Int) Bool {
	if s.entries == nil {
		s.entries = make(map[string]Int)
	}
	s.entries[key.String()] = new(big.Int).Set(value)
	return true
}

// CompilerMain handles process I/O for the Amber compiler. Amber owns the
// baseline format, the comparison, compilation, and package generation.
func CompilerMain(compile, snapshot func(String) String, gate, emitPackage func(String, String) String) {
	switch {
	case len(os.Args) == 3 && os.Args[1] == "check":
		runEntry(func() {
			validateGenerated(compile(load(os.Args[2])))
			fmt.Println("Amber source checked")
		})
	case len(os.Args) == 4 && os.Args[1] == "snapshot":
		runEntry(func() {
			save(os.Args[3], snapshot(load(os.Args[2])))
		})
	case (len(os.Args) == 4 || len(os.Args) == 5) && os.Args[1] == "gate":
		runEntry(func() {
			code := gate(load(os.Args[2]), load(os.Args[3]))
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
	default:
		Main(compile)
	}
}

func validateGenerated(code string) {
	dir, err := os.MkdirTemp("", "amber-check-")
	if err != nil {
		Fail(err.Error())
	}
	defer os.RemoveAll(dir)
	source := filepath.Join(dir, "generated.go")
	save(source, code)
	cmd := exec.Command("go", "build", "-o", filepath.Join(dir, "output"), source)
	if output, err := cmd.CombinedOutput(); err != nil {
		Fail(fmt.Sprintf("Go backend rejected the program: %v\n%s", err, output))
	}
}

func load(path string) string {
	value, err := readCompilerInput(path)
	if err != nil {
		return Fail(err.Error())
	}
	return string(value)
}

func save(path, value string) {
	if err := os.WriteFile(path, []byte(value), 0o666); err != nil {
		Fail(err.Error())
	}
}

func CheckArity(values Arguments, count int) {
	if len(values) != count {
		Fail(fmt.Sprintf("expected %d arguments, got %d", count, len(values)))
	}
}

func ReadInt(values Arguments, index int) Int {
	raw := bytes.TrimSpace(values[index])
	if len(raw) == 0 || (raw[0] != '-' && (raw[0] < '0' || raw[0] > '9')) {
		Fail(fmt.Sprintf("argument %d must be Int", index+1))
	}
	n, ok := new(big.Int).SetString(string(raw), 10)
	if !ok {
		Fail(fmt.Sprintf("argument %d must be Int", index+1))
	}
	return n
}

func ReadBool(values Arguments, index int) Bool {
	switch string(bytes.TrimSpace(values[index])) {
	case "true":
		return true
	case "false":
		return false
	default:
		Fail(fmt.Sprintf("argument %d must be Bool", index+1))
		return false
	}
}

// CheckedMain is the JSON boundary for verified functions exported by a module.
func CheckedMain(entries map[string]CheckedEntry) {
	Main(func(input String) String {
		var invocation struct {
			Function string    `json:"function"`
			Args     Arguments `json:"args"`
		}
		decoder := json.NewDecoder(strings.NewReader(input))
		decoder.DisallowUnknownFields()
		if err := decoder.Decode(&invocation); err != nil {
			return Fail(fmt.Sprintf("invalid invocation: %v", err))
		}
		var trailing any
		if err := decoder.Decode(&trailing); err != io.EOF {
			return Fail("expected exactly one JSON invocation")
		}
		fn, exists := entries[invocation.Function]
		if !exists {
			return Fail(fmt.Sprintf("unknown function %q", invocation.Function))
		}
		value, err := json.Marshal(fn(invocation.Args))
		if err != nil {
			return Fail(fmt.Sprintf("could not encode result: %v", err))
		}
		return string(value) + "\n"
	})
}
