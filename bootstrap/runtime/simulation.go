package runtime

import (
	"math/big"
	"slices"
	"sync"
)

const (
	simulationEpoch       = 1700000000
	defaultSimulationSeed = 1
)

// Simulation holds the deterministic clock, random stream and event trace of a run.
// Use NewSimulation to start an independent run.
type Simulation struct {
	mu       sync.Mutex
	time     Int
	random   uint32
	schedule uint32
	groups   uint64
	trace    []SimulationEvent
	faults   *storageFaultPlan
	writes   uint64
}

type SimulationEvent struct {
	Call      string `json:"call"`
	Arguments []Int  `json:"arguments,omitempty"`
	Value     any    `json:"value"`
}

type simulationInvocation struct {
	Function string            `json:"function"`
	Args     Arguments         `json:"args"`
	Seed     *uint32           `json:"seed"`
	Trace    bool              `json:"trace"`
	Sweep    *seedRange        `json:"sweep,omitempty"`
	Simulate bool              `json:"simulate,omitempty"`
	Faults   *storageFaultPlan `json:"faults,omitempty"`
}

type simulationRecordingValue struct {
	Result any               `json:"result"`
	Seed   uint32            `json:"seed"`
	Trace  []SimulationEvent `json:"trace"`
	Faults *storageFaultPlan `json:"faults,omitempty"`
}

func executeSimulation(fn SimulationEntry, args Arguments, seed uint32, faults *storageFaultPlan) (any, *Simulation) {
	sim := NewSimulation(seed)
	if faults.hasWrites() {
		sim.faults = faults
	}
	return fn(args, sim), sim
}

func makeRecording(result any, seed uint32, sim *Simulation) simulationRecordingValue {
	return simulationRecordingValue{result, seed, sim.Trace(), sim.faults}
}

func NewSimulation(seed uint32) *Simulation {
	return &Simulation{random: seed, schedule: seed ^ 0x9e3779b9}
}

func stepRandom(state uint32) uint32 {
	return state*1664525 + 1013904223
}

func (s *Simulation) Now() Int {
	s.mu.Lock()
	defer s.mu.Unlock()
	value := s.time
	if value == nil {
		value = big.NewInt(simulationEpoch)
	}
	s.time = new(big.Int).Add(value, big.NewInt(1))
	s.trace = append(s.trace, SimulationEvent{Call: "sim.now", Value: new(big.Int).Set(value)})
	return value
}

func (s *Simulation) Roll() Int {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.random = stepRandom(s.random)
	value := int64(s.random % 100)
	s.trace = append(s.trace, SimulationEvent{Call: "sim.roll", Value: value})
	return big.NewInt(value)
}

// NewStorage creates an empty store whose operations enter this run's trace.
func (s *Simulation) NewStorage() *StorageState {
	return &StorageState{simulation: s}
}

// RequireInfallibleStorage protects a function whose contracts depend on writes succeeding.
func (s *Simulation) RequireInfallibleStorage() {
	if s.faults.hasWrites() {
		Fail("E_FAULT_CONTRACT: storage write failures could violate a contract or call precondition")
	}
}

func (s *Simulation) recordWrite(key, value Int) bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.writes++
	wrote := true
	if s.faults.hasWrites() && s.writes <= 1<<32-1 {
		_, failed := slices.BinarySearch(s.faults.Write, uint32(s.writes))
		wrote = !failed
	}
	s.trace = append(s.trace, storageEvent("sim.save", wrote, key, value))
	return wrote
}

func (s *Simulation) recordStorage(call string, value any, arguments ...Int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.trace = append(s.trace, storageEvent(call, value, arguments...))
}

func storageEvent(call string, value any, arguments ...Int) SimulationEvent {
	for index, arg := range arguments {
		arguments[index] = new(big.Int).Set(arg)
	}
	return SimulationEvent{Call: call, Arguments: arguments, Value: value}
}

func (s *Simulation) Trace() []SimulationEvent {
	s.mu.Lock()
	defer s.mu.Unlock()
	trace := make([]SimulationEvent, len(s.trace))
	for index, event := range s.trace {
		trace[index] = event
		if value, ok := event.Value.(Int); ok {
			trace[index].Value = new(big.Int).Set(value)
		}
		if event.Arguments != nil {
			trace[index].Arguments = make([]Int, len(event.Arguments))
			for argIndex, argument := range event.Arguments {
				trace[index].Arguments[argIndex] = new(big.Int).Set(argument)
			}
		}
	}
	return trace
}
