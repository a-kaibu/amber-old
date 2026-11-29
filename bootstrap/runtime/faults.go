package runtime

import (
	"bytes"
	"encoding/json"
	"fmt"
	"slices"
)

type faultPlan struct {
	Write     []uint32   `json:"write,omitempty"`
	Delay     [][]uint32 `json:"delay,omitempty"`
	Partition [][]uint32 `json:"partition,omitempty"`
	Crash     [][]uint32 `json:"crash,omitempty"`
}

func (plan *faultPlan) UnmarshalJSON(data []byte) error {
	data = bytes.TrimSpace(data)
	var decoded faultPlan
	switch {
	case len(data) > 0 && data[0] == '[':
		if err := json.Unmarshal(data, &decoded.Write); err != nil {
			return fmt.Errorf("E_FAULT_PLAN: invalid write faults: %w", err)
		}
	case len(data) > 0 && data[0] == '{':
		var entries map[string]json.RawMessage
		if err := json.Unmarshal(data, &entries); err != nil {
			return fmt.Errorf("E_FAULT_PLAN: invalid fault plan: %w", err)
		}
		for kind, raw := range entries {
			var err error
			switch kind {
			case "write":
				err = json.Unmarshal(raw, &decoded.Write)
				if err != nil || decoded.Write == nil {
					return fmt.Errorf("E_FAULT_PLAN: write faults must be an array of unsigned 32-bit call numbers")
				}
			case "delay":
				decoded.Delay, err = parseFaultRows(raw, kind, 2)
			case "partition":
				decoded.Partition, err = parseFaultRows(raw, kind, 4)
			case "crash":
				decoded.Crash, err = parseFaultRows(raw, kind, 3)
			default:
				return fmt.Errorf("E_FAULT_PLAN: unsupported fault kind %q", kind)
			}
			if err != nil {
				return err
			}
		}
	default:
		return fmt.Errorf("E_FAULT_PLAN: expected a fault object or a write fault array")
	}
	slices.Sort(decoded.Write)
	for index, call := range decoded.Write {
		if call == 0 {
			return fmt.Errorf("E_FAULT_PLAN: call numbers start at one")
		}
		if index > 0 && call == decoded.Write[index-1] {
			return fmt.Errorf("E_FAULT_PLAN: duplicate write fault entry")
		}
	}
	*plan = decoded
	return nil
}

func parseFaultRows(raw []byte, kind string, width int) ([][]uint32, error) {
	var entries [][]*uint32
	if err := json.Unmarshal(raw, &entries); err != nil || entries == nil {
		return nil, fmt.Errorf("E_FAULT_PLAN: %s faults must be an array of rows", kind)
	}
	rows := make([][]uint32, len(entries))
	for i, entry := range entries {
		if len(entry) != width {
			return nil, fmt.Errorf("E_FAULT_PLAN: invalid %s fault entry", kind)
		}
		row := make([]uint32, width)
		for j, value := range entry {
			if value == nil {
				return nil, fmt.Errorf("E_FAULT_PLAN: invalid %s fault entry", kind)
			}
			row[j] = *value
		}
		if kind == "delay" {
			if row[0] == 0 {
				return nil, fmt.Errorf("E_FAULT_PLAN: call numbers start at one")
			}
		} else if row[width-2] == 0 || row[width-2] >= row[width-1] {
			return nil, fmt.Errorf("E_FAULT_PLAN: fault intervals require 1 <= start < end")
		}
		if kind == "partition" {
			if row[0] == row[1] {
				return nil, fmt.Errorf("E_FAULT_PLAN: partition endpoints must differ")
			}
			if row[0] > row[1] {
				row[0], row[1] = row[1], row[0]
			}
		}
		rows[i] = row
	}
	slices.SortFunc(rows, slices.Compare[[]uint32])
	for index := 1; index < len(rows); index++ {
		if slices.Equal(rows[index-1], rows[index]) || kind == "delay" && rows[index-1][0] == rows[index][0] {
			return nil, fmt.Errorf("E_FAULT_PLAN: duplicate %s fault entry", kind)
		}
	}
	return rows, nil
}

func (plan *faultPlan) hasWrites() bool {
	return plan != nil && len(plan.Write) > 0
}

func (plan *faultPlan) nonempty() bool {
	return plan != nil && len(plan.Write)+len(plan.Delay)+len(plan.Partition)+len(plan.Crash) > 0
}
