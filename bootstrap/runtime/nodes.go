package runtime

import (
	"maps"
	"math/big"
	"slices"
	"sort"
	"strconv"
)

const nodeOptionKind = "Option$<Int>"

type nodeMessage struct {
	from, to Int
	value    Int
	ready    uint64
}

type nodeWorld struct {
	tick, sends uint64
	offline     map[uint32]bool
	local       map[string]map[string]Int
	inFlight    []nodeMessage
}

func (s *Simulation) advanceNodes() {
	world := &s.nodes
	world.tick++
	if s.faults == nil || len(s.faults.Crash) == 0 {
		return
	}
	offline := make(map[uint32]bool)
	for _, row := range s.faults.Crash {
		if activeInterval(world.tick, row[1], row[2]) {
			offline[row[0]] = true
		}
	}
	tick := new(big.Int).SetUint64(world.tick)
	stopped := false
	for _, node := range slices.Sorted(maps.Keys(offline)) {
		if !world.offline[node] {
			stopped = true
			delete(world.local, strconv.FormatUint(uint64(node), 10))
			s.trace = append(s.trace, simulationEvent("sim.crash", false, new(big.Int).SetUint64(uint64(node)), tick))
		}
	}
	if stopped {
		world.inFlight = slices.DeleteFunc(world.inFlight, func(message nodeMessage) bool {
			node, ok := faultNode(message.to)
			return ok && offline[node] && !world.offline[node]
		})
	}
	for _, node := range slices.Sorted(maps.Keys(world.offline)) {
		if !offline[node] {
			s.trace = append(s.trace, simulationEvent("sim.restart", true, new(big.Int).SetUint64(uint64(node)), tick))
		}
	}
	world.offline = offline
}

func activeInterval(tick uint64, start, end uint32) bool {
	return uint64(start) <= tick && tick < uint64(end)
}

func faultNode(value Int) (uint32, bool) {
	return uint32(value.Uint64()), value.IsUint64() && value.Uint64() <= 1<<32-1
}

func (s *Simulation) nodeAlive(node Int) bool {
	number, bounded := faultNode(node)
	return !bounded || !s.nodes.offline[number]
}

func (s *Simulation) connected(from, to Int) bool {
	if s.faults == nil {
		return true
	}
	left, knownLeft := faultNode(from)
	right, knownRight := faultNode(to)
	if !knownLeft || !knownRight {
		return true
	}
	if left > right {
		left, right = right, left
	}
	for _, row := range s.faults.Partition {
		if row[0] == left && row[1] == right && activeInterval(s.nodes.tick, row[2], row[3]) {
			return false
		}
	}
	return true
}

func (s *Simulation) Send(from, to, value Int) Bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.advanceNodes()
	world := &s.nodes
	world.sends++
	sent := s.nodeAlive(from) && s.nodeAlive(to) && s.connected(from, to)
	if sent {
		ready := world.tick
		if s.faults != nil {
			delays := s.faults.Delay
			index := sort.Search(len(delays), func(index int) bool { return uint64(delays[index][0]) >= world.sends })
			if index < len(delays) && uint64(delays[index][0]) == world.sends {
				ready += uint64(delays[index][1])
			}
		}
		world.inFlight = append(world.inFlight, nodeMessage{new(big.Int).Set(from), new(big.Int).Set(to), new(big.Int).Set(value), ready})
	}
	s.trace = append(s.trace, simulationEvent("sim.send", sent, from, to, value))
	return sent
}

func (s *Simulation) Receive(node Int) Variant {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.advanceNodes()
	value := NewVariant(nodeOptionKind, "None")
	if s.nodeAlive(node) {
		for i, message := range s.nodes.inFlight {
			if message.to.Cmp(node) == 0 && message.ready <= s.nodes.tick && s.connected(message.from, node) {
				value = NewVariant(nodeOptionKind, "Some", message.value)
				s.nodes.inFlight = slices.Delete(s.nodes.inFlight, i, i+1)
				break
			}
		}
	}
	s.trace = append(s.trace, simulationEvent("sim.receive", value, node))
	return value
}

func (s *Simulation) Alive(node Int) Bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.advanceNodes()
	alive := s.nodeAlive(node)
	s.trace = append(s.trace, simulationEvent("sim.alive", alive, node))
	return alive
}

func (s *Simulation) GetLocal(node, key Int) Variant {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.advanceNodes()
	value := NewVariant(nodeOptionKind, "None")
	if saved, exists := s.nodes.local[node.String()][key.String()]; exists && s.nodeAlive(node) {
		value = NewVariant(nodeOptionKind, "Some", new(big.Int).Set(saved))
	}
	s.trace = append(s.trace, simulationEvent("sim.get_local", value, node, key))
	return value
}

func (s *Simulation) PutLocal(node, key, value Int) Bool {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.advanceNodes()
	alive := s.nodeAlive(node)
	if alive {
		if s.nodes.local == nil {
			s.nodes.local = make(map[string]map[string]Int)
		}
		name := node.String()
		if s.nodes.local[name] == nil {
			s.nodes.local[name] = make(map[string]Int)
		}
		s.nodes.local[name][key.String()] = new(big.Int).Set(value)
	}
	s.trace = append(s.trace, simulationEvent("sim.put_local", alive, node, key, value))
	return alive
}
