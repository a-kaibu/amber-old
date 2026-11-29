package runtime

import (
	"bytes"
	"encoding/json"
	"fmt"
	"math/big"
	"strings"
)

type foreignEvent struct {
	Call      string          `json:"call"`
	Arguments Arguments       `json:"arguments,omitempty"`
	Value     json.RawMessage `json:"value"`
}

func ForeignSigned(value int64) Int    { return big.NewInt(value) }
func ForeignUnsigned(value uint64) Int { return new(big.Int).SetUint64(value) }

// ForeignCall records a checked boundary value or supplies it from a replay.
func ForeignCall[T Int | Bool](sim *Simulation, name string, args []any, invoke func() T, decode func(Arguments, int) T, valid func(T) bool) T {
	var value T
	if event := sim.nextForeign(name); event != nil {
		if len(event.Arguments) != len(args) {
			Fail("E_FOREIGN_REPLAY: arguments differ for " + name)
		}
		for i, argument := range args {
			encoded, err := json.Marshal(argument)
			if err != nil || !bytes.Equal(bytes.TrimSpace(event.Arguments[i]), encoded) {
				Fail("E_FOREIGN_REPLAY: arguments differ for " + name)
			}
		}
		value = decode(Arguments{event.Value}, 0)
	} else {
		value = invoke()
	}
	if !valid(value) {
		Fail("E_FOREIGN_POSTCONDITION: external result violates ABI, refinement or contract of " + name)
	}
	sim.mu.Lock()
	defer sim.mu.Unlock()
	traceArgs := make([]any, len(args))
	for i, arg := range args {
		traceArgs[i] = cloneEventValue(arg)
	}
	sim.trace = append(sim.trace, SimulationEvent{Call: name, Arguments: traceArgs, Value: cloneEventValue(value)})
	return value
}

func (s *Simulation) nextForeign(name string) *foreignEvent {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.foreignReplay == nil {
		return nil
	}
	events := *s.foreignReplay
	if s.foreignIndex >= len(events) {
		Fail("E_FOREIGN_REPLAY: missing recorded call to " + name)
	}
	event := &events[s.foreignIndex]
	if event.Call != name {
		Fail(fmt.Sprintf("E_FOREIGN_REPLAY: expected call to %s, found %s", name, event.Call))
	}
	s.foreignIndex++
	return event
}

func (s *Simulation) finishForeign() {
	if s.foreignReplay != nil && s.foreignIndex != len(*s.foreignReplay) {
		Fail("E_FOREIGN_REPLAY: recording contains unused foreign calls")
	}
}

func foreignRecording(trace any) *[]foreignEvent {
	data, err := json.Marshal(trace)
	if err != nil {
		Fail(err.Error())
	}
	var events []foreignEvent
	if err := json.Unmarshal(data, &events); err != nil {
		Fail("E_FOREIGN_REPLAY: invalid effect trace")
	}
	foreign := events[:0]
	for _, event := range events {
		if !strings.HasPrefix(event.Call, "sim.") {
			if !validQualifiedName(event.Call) || len(event.Value) == 0 {
				Fail("E_FOREIGN_REPLAY: malformed foreign call")
			}
			foreign = append(foreign, event)
		}
	}
	if foreign == nil {
		foreign = []foreignEvent{}
	}
	return &foreign
}
