package runtime

import (
	"bytes"
	"encoding/json"
	"fmt"
	"slices"
)

type storageFaultPlan struct {
	Write []uint32 `json:"write,omitempty"`
}

func (plan *storageFaultPlan) UnmarshalJSON(data []byte) error {
	data = bytes.TrimSpace(data)
	var writes []uint32
	switch {
	case len(data) > 0 && data[0] == '[':
		if err := json.Unmarshal(data, &writes); err != nil {
			return fmt.Errorf("E_FAULT_PLAN: invalid write faults: %w", err)
		}
	case len(data) > 0 && data[0] == '{':
		var entries map[string]json.RawMessage
		if err := json.Unmarshal(data, &entries); err != nil {
			return fmt.Errorf("E_FAULT_PLAN: invalid fault plan: %w", err)
		}
		for kind, raw := range entries {
			if kind != "write" {
				return fmt.Errorf("E_FAULT_PLAN: unsupported fault kind %q", kind)
			}
			if err := json.Unmarshal(raw, &writes); err != nil || writes == nil {
				return fmt.Errorf("E_FAULT_PLAN: write faults must be an array of unsigned 32-bit call numbers")
			}
		}
	default:
		return fmt.Errorf("E_FAULT_PLAN: expected a fault object or a write fault array")
	}
	slices.Sort(writes)
	for index, call := range writes {
		if call == 0 {
			return fmt.Errorf("E_FAULT_PLAN: call numbers start at one")
		}
		if index > 0 && call == writes[index-1] {
			return fmt.Errorf("E_FAULT_PLAN: duplicate write fault entry")
		}
	}
	plan.Write = writes
	return nil
}

func (plan *storageFaultPlan) hasWrites() bool {
	return plan != nil && len(plan.Write) > 0
}
