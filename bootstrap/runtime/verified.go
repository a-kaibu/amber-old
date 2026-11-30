package runtime

import (
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"math/big"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync"
	"unicode/utf8"
)

type CheckedEntry func([]json.RawMessage) any
type SimulationEntry func(Arguments, *Simulation) any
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
type StorageState struct {
	entries    map[string]Int
	simulation *Simulation
}

func (s *StorageState) Load(key Int) Int {
	value := s.Read(key)
	if s.simulation != nil {
		s.simulation.recordStorage("sim.load", value, key)
	}
	return value
}

// Read takes a storage snapshot for a contract without generating an event.
func (s *StorageState) Read(key Int) Int {
	if value, ok := s.entries[key.String()]; ok {
		return new(big.Int).Set(value)
	}
	return new(big.Int)
}

func (s *StorageState) Save(key, value Int) Bool {
	if s.simulation != nil && !s.simulation.recordWrite(key, value) {
		return false
	}
	if s.entries == nil {
		s.entries = make(map[string]Int)
	}
	s.entries[key.String()] = new(big.Int).Set(value)
	return true
}

func validateGenerated(code string) {
	dir, err := os.MkdirTemp("", "amber-check-")
	if err != nil {
		Fail(err.Error())
	}
	defer os.RemoveAll(dir)
	buildGenerated(dir, code)
}

func buildGenerated(dir string, code string) string {
	source := filepath.Join(dir, "generated.go")
	binary := filepath.Join(dir, "output.exe")
	save(source, code)
	cmd := exec.Command("go", "build", "-o", binary, source)
	if output, err := cmd.CombinedOutput(); err != nil {
		Fail(fmt.Sprintf("Go backend rejected the program: %v\n%s", err, output))
	}
	return binary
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

func ReadString(values Arguments, index int) String {
	raw := bytes.TrimSpace(values[index])
	var value string
	if len(raw) != 0 && raw[0] == '"' && json.Unmarshal(raw, &value) == nil {
		return value
	}
	var fields map[string]json.RawMessage
	if json.Unmarshal(raw, &fields) == nil && len(fields) == 1 {
		encoded := bytes.TrimSpace(fields["bytes"])
		if len(encoded) != 0 && encoded[0] == '"' && json.Unmarshal(encoded, &value) == nil {
			if decoded, err := hex.DecodeString(value); err == nil {
				return string(decoded)
			}
		}
	}
	return Fail(fmt.Sprintf("argument %d must be a String or a hexadecimal bytes object", index+1))
}

func jsonText(value any) any {
	if text, ok := value.(String); ok && !utf8.ValidString(text) {
		return struct {
			Bytes string `json:"bytes"`
		}{hex.EncodeToString([]byte(text))}
	}
	return value
}

// CheckedMain is the JSON boundary for verified functions exported by a module.
func CheckedMain(entries map[string]CheckedEntry) {
	runs := make(map[string]SimulationEntry, len(entries))
	for name, entry := range entries {
		runs[name] = func(args Arguments, _ *Simulation) any { return entry(args) }
	}
	SimulationMain(runs)
}

func SimulationMain(entries map[string]SimulationEntry, booleanTargets ...map[string]uint64) {
	var targets map[string]uint64
	if len(booleanTargets) > 0 {
		targets = booleanTargets[0]
	}
	runSimulationMain(simulationProgram{entries: entries, targets: targets})
}

func SimulationMainWithPlans(entries map[string]SimulationEntry, targets map[string]uint64, defaults map[string][]uint32) {
	plans := make(map[string]*faultPlan, len(defaults))
	for name, writes := range defaults {
		plan := &faultPlan{Write: slices.Clone(writes)}
		slices.Sort(plan.Write)
		plans[name] = plan
	}
	runSimulationMain(simulationProgram{entries: entries, targets: targets, plans: plans, faultAware: true})
}

func SimulationMainWithFaultPlans(entries map[string]SimulationEntry, targets map[string]uint64, defaults map[string]string) {
	SimulationMainWithTests(entries, targets, defaults, nil)
}

func SimulationMainWithTests(entries map[string]SimulationEntry, targets map[string]uint64, defaults map[string]string, tests map[string]TestTarget) {
	plans := make(map[string]*faultPlan, len(defaults))
	for name, raw := range defaults {
		plan := new(faultPlan)
		if err := json.Unmarshal([]byte(raw), plan); err != nil {
			runEntry(func() { Fail(err.Error()) })
		}
		plans[name] = plan
	}
	runSimulationMain(simulationProgram{entries: entries, targets: targets, plans: plans, faultAware: true, tests: tests})
}

func runSimulationMain(program simulationProgram) {
	if standaloneSimulation(program) {
		return
	}
	Main(func(input String) String {
		var invocation simulationInvocation
		decoder := json.NewDecoder(strings.NewReader(input))
		decoder.DisallowUnknownFields()
		if err := decoder.Decode(&invocation); err != nil {
			return Fail(fmt.Sprintf("invalid invocation: %v", err))
		}
		var trailing any
		if err := decoder.Decode(&trailing); err != io.EOF {
			return Fail("expected exactly one JSON invocation")
		}
		return simulationJSON(program.invoke(invocation))
	})
}

func simulationJSON(result any) string {
	value, err := json.Marshal(jsonText(result))
	if err != nil {
		return Fail(fmt.Sprintf("could not encode result: %v", err))
	}
	return string(value) + "\n"
}

func (program simulationProgram) invoke(invocation simulationInvocation) any {
	if invocation.Tests != nil {
		return program.runTests(*invocation.Tests)
	}
	if invocation.Faults.nonempty() && !program.faultAware {
		return Fail("E_FAULT_CONTRACT: recompile this program for storage fault injection")
	}
	if invocation.Simulate {
		return program.simulate(invocation.Function)
	}
	if invocation.Sweep != nil {
		return program.sweep(invocation.Function, invocation.Args, *invocation.Sweep, invocation.Faults)
	}
	fn, exists := program.entries[invocation.Function]
	if !exists {
		return Fail(fmt.Sprintf("unknown function %q", invocation.Function))
	}
	seed := uint32(defaultSimulationSeed)
	if invocation.Seed != nil {
		seed = *invocation.Seed
	}
	result, sim := executeSimulation(fn, invocation.Args, seed, invocation.Faults, invocation.Foreign)
	if invocation.Trace {
		return makeRecording(result, seed, sim)
	}
	return result
}
