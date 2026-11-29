package runtime

import "math/big"

// Parallel schedules whole expressions in each lane. Nested groups finish
// inside the selected expression and share the same scheduling stream.
func (s *Simulation) Parallel(kind string, left, right []func() any) Variant {
	s.mu.Lock()
	group := s.groups
	s.groups++
	s.mu.Unlock()

	lanes := [2][]func() any{left, right}
	steps := [2]int{}
	results := [2]any{}
	ready := []int{0, 1}
	for len(ready) != 0 {
		s.mu.Lock()
		s.schedule = stepRandom(s.schedule)
		index := int(s.schedule>>16) % len(ready)
		lane := ready[index]
		step := steps[lane]
		s.trace = append(s.trace, SimulationEvent{
			Call:      "sim.schedule",
			Arguments: []Int{new(big.Int).SetUint64(group), big.NewInt(int64(step))},
			Value:     lane,
		})
		s.mu.Unlock()

		value := lanes[lane][step]()
		steps[lane]++
		if steps[lane] == len(lanes[lane]) {
			results[lane] = value
			ready = append(ready[:index], ready[index+1:]...)
		}
	}
	return NewVariant(kind, "Both", results[0], results[1])
}
