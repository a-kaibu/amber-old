package runtime

import (
	"math/big"
	"sync"
)

const (
	simulationEpoch       = 1700000000
	defaultSimulationSeed = 1
)

// Simulation holds the deterministic clock, random stream and event trace of a run.
// Use NewSimulation to start an independent run.
type Simulation struct {
	mu     sync.Mutex
	time   Int
	random uint32
	trace  []SimulationEvent
}

type SimulationEvent struct {
	Call      string `json:"call"`
	Arguments []Int  `json:"arguments,omitempty"`
	Value     any    `json:"value"`
}

type simulationInvocation struct {
	Function string     `json:"function"`
	Args     Arguments  `json:"args"`
	Seed     *uint32    `json:"seed"`
	Trace    bool       `json:"trace"`
	Sweep    *seedRange `json:"sweep,omitempty"`
	Simulate bool       `json:"simulate,omitempty"`
}

type simulationRecordingValue struct {
	Result any               `json:"result"`
	Seed   uint32            `json:"seed"`
	Trace  []SimulationEvent `json:"trace"`
}

func executeSimulation(fn SimulationEntry, args Arguments, seed uint32) (any, *Simulation) {
	sim := NewSimulation(seed)
	return fn(args, sim), sim
}

func makeRecording(result any, seed uint32, sim *Simulation) simulationRecordingValue {
	return simulationRecordingValue{result, seed, sim.Trace()}
}

func NewSimulation(seed uint32) *Simulation {
	return &Simulation{random: seed}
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
	s.random = s.random*1664525 + 1013904223
	value := int64(s.random % 100)
	s.trace = append(s.trace, SimulationEvent{Call: "sim.roll", Value: value})
	return big.NewInt(value)
}

// NewStorage creates an empty store whose operations enter this run's trace.
func (s *Simulation) NewStorage() *StorageState {
	return &StorageState{simulation: s}
}

func (s *Simulation) recordStorage(call string, value any, arguments ...Int) {
	s.mu.Lock()
	defer s.mu.Unlock()
	for index, arg := range arguments {
		arguments[index] = new(big.Int).Set(arg)
	}
	s.trace = append(s.trace, SimulationEvent{Call: call, Arguments: arguments, Value: value})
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
