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
	mu            sync.Mutex
	time          Int
	random        uint32
	schedule      uint32
	groups        uint64
	trace         []SimulationEvent
	faults        *faultPlan
	writes        uint64
	nodes         nodeWorld
	foreignReplay *[]foreignEvent
	foreignIndex  int
}

type SimulationEvent struct {
	Call      string `json:"call"`
	Arguments []any  `json:"arguments,omitempty"`
	Value     any    `json:"value"`
}

type simulationInvocation struct {
	Function string          `json:"function"`
	Args     Arguments       `json:"args"`
	Seed     *uint32         `json:"seed"`
	Trace    bool            `json:"trace"`
	Sweep    *seedRange      `json:"sweep,omitempty"`
	Simulate bool            `json:"simulate,omitempty"`
	Faults   *faultPlan      `json:"faults,omitempty"`
	Tests    *testSelection  `json:"tests,omitempty"`
	Foreign  *[]foreignEvent `json:"foreign_replay,omitempty"`
}

type simulationRecordingValue struct {
	Result any               `json:"result"`
	Seed   uint32            `json:"seed"`
	Trace  []SimulationEvent `json:"trace"`
	Faults *faultPlan        `json:"faults,omitempty"`
}

func executeSimulation(fn SimulationEntry, args Arguments, seed uint32, faults *faultPlan, replay *[]foreignEvent) (any, *Simulation) {
	sim := NewSimulation(seed)
	sim.foreignReplay = replay
	if faults.nonempty() {
		sim.faults = faults
	}
	value := fn(args, sim)
	sim.finishForeign()
	return value, sim
}

func makeRecording(result any, seed uint32, sim *Simulation) simulationRecordingValue {
	return simulationRecordingValue{jsonText(result), seed, sim.Trace(), sim.faults}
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
	s.trace = append(s.trace, simulationEvent("sim.save", wrote, key, value))
	return wrote
}

func (s *Simulation) recordStorage(call string, value any, arguments ...Int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.trace = append(s.trace, simulationEvent(call, value, arguments...))
}

func simulationEvent(call string, value any, arguments ...Int) SimulationEvent {
	args := make([]any, len(arguments))
	for index, arg := range arguments {
		args[index] = cloneEventValue(arg)
	}
	return SimulationEvent{Call: call, Arguments: args, Value: cloneEventValue(value)}
}

func cloneEventValue(value any) any {
	switch typed := value.(type) {
	case Int:
		return new(big.Int).Set(typed)
	case Variant:
		fields := make([]any, len(typed.fields))
		for index, field := range typed.fields {
			fields[index] = cloneEventValue(field)
		}
		return NewVariant(typed.kind, typed.tag, fields...)
	default:
		return value
	}
}

func (s *Simulation) Trace() []SimulationEvent {
	s.mu.Lock()
	defer s.mu.Unlock()
	trace := make([]SimulationEvent, len(s.trace))
	for index, event := range s.trace {
		trace[index] = event
		trace[index].Value = cloneEventValue(event.Value)
		if event.Arguments != nil {
			trace[index].Arguments = make([]any, len(event.Arguments))
			for argIndex, argument := range event.Arguments {
				trace[index].Arguments[argIndex] = cloneEventValue(argument)
			}
		}
	}
	return trace
}
