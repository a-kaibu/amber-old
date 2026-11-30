package runtime

import (
	"encoding/json"
	"testing"
)

func TestBinaryStringJSON(t *testing.T) {
	args := Arguments{json.RawMessage(`{"bytes":"80FF00"}`)}
	value := ReadString(args, 0)
	if value != "\x80\xff\x00" {
		t.Fatalf("decoded String = %q", value)
	}
	if result := simulationJSON(value); result != "{\"bytes\":\"80ff00\"}\n" {
		t.Fatalf("encoded String = %s", result)
	}
	if result := simulationJSON("雪"); result != "\"雪\"\n" {
		t.Fatalf("encoded UTF-8 String = %s", result)
	}
	packet := NewVariant("Envelope", "Packet", NewVariant("Option$<String>", "Some", value))
	result := simulationJSON(makeRecording(packet, 1, NewSimulation(1)))
	var record struct {
		Result json.RawMessage `json:"result"`
	}
	if err := json.Unmarshal([]byte(result), &record); err != nil {
		t.Fatal(err)
	}
	want := `{"tag":"Packet","values":[{"tag":"Some","values":[{"bytes":"80ff00"}]}]}`
	if string(record.Result) != want {
		t.Fatalf("recorded result = %s", record.Result)
	}
}
