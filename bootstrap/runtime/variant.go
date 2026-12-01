package runtime

import (
	"bytes"
	"encoding/json"
	"fmt"
)

type Variant struct {
	kind   string
	tag    string
	fields []any
}

func NewVariant(kind, tag string, fields ...any) Variant {
	return Variant{kind: kind, tag: tag, fields: append([]any(nil), fields...)}
}

func (v Variant) Is(kind, tag string) bool { return v.kind == kind && v.tag == tag }
func (v Variant) Arity() int               { return len(v.fields) }
func (v Variant) Field(index int) any      { return v.fields[index] }

func IsValue[T any](value any) bool {
	_, ok := value.(T)
	return ok
}

func VariantEqual(a, b Variant) Bool {
	if !a.Is(b.kind, b.tag) || a.Arity() != b.Arity() {
		return false
	}
	for i, field := range a.fields {
		switch left := field.(type) {
		case Int:
			right, ok := b.fields[i].(Int)
			if !ok || left == nil || right == nil || left.Cmp(right) != 0 {
				return false
			}
		case Bool:
			right, ok := b.fields[i].(Bool)
			if !ok || left != right {
				return false
			}
		case String:
			right, ok := b.fields[i].(String)
			if !ok || left != right {
				return false
			}
		case Variant:
			right, ok := b.fields[i].(Variant)
			if !ok || !VariantEqual(left, right) {
				return false
			}
		default:
			return false
		}
	}
	return true
}

func (v Variant) MarshalJSON() ([]byte, error) {
	if len(v.fields) == 0 {
		return json.Marshal(v.tag)
	}
	fields := make([]any, len(v.fields))
	for i, field := range v.fields {
		fields[i] = jsonText(field)
	}
	return json.Marshal(struct {
		Tag    string `json:"tag"`
		Values []any  `json:"values"`
	}{v.tag, fields})
}

func ReadVariant(values Arguments, index int, kind string, decode func(string, Arguments) Variant) Variant {
	raw := bytes.TrimSpace(values[index])
	var tag string
	if len(raw) != 0 && raw[0] == '"' && json.Unmarshal(raw, &tag) == nil {
		return decode(tag, nil)
	}
	var value struct {
		Tag    string    `json:"tag"`
		Values Arguments `json:"values"`
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	if len(raw) != 0 && raw[0] == '{' && decoder.Decode(&value) == nil && value.Tag != "" && len(value.Values) != 0 {
		return decode(value.Tag, value.Values)
	}
	Fail(fmt.Sprintf("argument %d must be a %s variant", index+1, kind))
	return Variant{}
}

func PairDecoder[L, R any](kind string, left func(Arguments, int) L, right func(Arguments, int) R) func(Arguments, int) Variant {
	return func(values Arguments, index int) Variant {
		return ReadVariant(values, index, kind, func(tag string, items Arguments) Variant {
			if tag != "Both" {
				Fail(fmt.Sprintf("unknown variant for %s: %s", kind, tag))
			}
			CheckArity(items, 2)
			return NewVariant(kind, "Both", left(items, 0), right(items, 1))
		})
	}
}

func OptionDecoder[T any](kind string, payload func(Arguments, int) T) func(Arguments, int) Variant {
	return func(values Arguments, index int) Variant {
		return ReadVariant(values, index, kind, func(tag string, items Arguments) Variant {
			switch tag {
			case "None":
				CheckArity(items, 0)
				return NewVariant(kind, "None")
			case "Some":
				CheckArity(items, 1)
				return NewVariant(kind, "Some", payload(items, 0))
			default:
				Fail(fmt.Sprintf("unknown variant for %s: %s", kind, tag))
				return Variant{}
			}
		})
	}
}

func ResultDecoder[T, E any](kind string, ok func(Arguments, int) T, failed func(Arguments, int) E) func(Arguments, int) Variant {
	return func(values Arguments, index int) Variant {
		return ReadVariant(values, index, kind, func(tag string, items Arguments) Variant {
			CheckArity(items, 1)
			switch tag {
			case "Ok":
				return NewVariant(kind, "Ok", ok(items, 0))
			case "Err":
				return NewVariant(kind, "Err", failed(items, 0))
			default:
				Fail(fmt.Sprintf("unknown variant for %s: %s", kind, tag))
				return Variant{}
			}
		})
	}
}

func VectorDecoder[T any](kind string, count int, element func(Arguments, int) T) func(Arguments, int) Variant {
	return func(values Arguments, index int) Variant {
		return ReadVariant(values, index, kind, func(tag string, items Arguments) Variant {
			if tag != "Items" {
				Fail(fmt.Sprintf("unknown vector variant for %s: %s", kind, tag))
			}
			CheckArity(items, count)
			fields := make([]any, count)
			for i := range count {
				fields[i] = element(items, i)
			}
			return Variant{kind: kind, tag: "Items", fields: fields}
		})
	}
}

func vectorIndex(vector Variant, index Int) uint64 {
	if index == nil || !index.IsUint64() || index.Uint64() >= uint64(len(vector.fields)) {
		Fail("E_INDEX: vector index is out of bounds")
	}
	return index.Uint64()
}

func VectorAt(vector Variant, index Int) any {
	return vector.fields[vectorIndex(vector, index)]
}

func VectorReplaceAt(vector Variant, index Int, replacement any) Variant {
	position := vectorIndex(vector, index)
	fields := append([]any(nil), vector.fields...)
	fields[position] = replacement
	return Variant{kind: vector.kind, tag: vector.tag, fields: fields}
}

func ConcatVector(kind string, left, right Variant) Variant {
	fields := make([]any, 0, len(left.fields)+len(right.fields))
	fields = append(fields, left.fields...)
	fields = append(fields, right.fields...)
	return Variant{kind: kind, tag: "Items", fields: fields}
}
