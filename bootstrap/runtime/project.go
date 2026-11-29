package runtime

import (
	"bytes"
	json "encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"regexp"
	"sort"
	"strings"
	"unicode/utf8"
)

type projectPolicy struct {
	Layers map[string]layerPolicy `json:"layers"`
}

type layerPolicy struct {
	DependsOn []string `json:"depends_on"`
	Effects   []string `json:"effects"`
}

var layerIdentifier = regexp.MustCompile(`^[a-zA-Z_][a-zA-Z_0-9]*$`)

func readCompilerInput(path string) ([]byte, error) {
	info, err := os.Stat(path)
	if err != nil {
		return nil, err
	}
	if !info.IsDir() {
		return os.ReadFile(path)
	}

	policy, err := readProjectPolicy(filepath.Join(path, "policy.json"))
	if err != nil {
		return nil, fmt.Errorf("E_POLICY: %w", err)
	}
	entries, err := os.ReadDir(path)
	if err != nil {
		return nil, err
	}
	var packed bytes.Buffer
	packed.WriteByte(30)
	packed.WriteString(policy)
	packed.WriteByte(31)
	count := 0
	for _, entry := range entries {
		if filepath.Ext(entry.Name()) != ".amber" {
			continue
		}
		if !entry.Type().IsRegular() {
			return nil, fmt.Errorf("E_MODULE: %s must be a regular file", entry.Name())
		}
		source, err := os.ReadFile(filepath.Join(path, entry.Name()))
		if err != nil {
			return nil, err
		}
		source = bytes.TrimPrefix(source, []byte("\xef\xbb\xbf"))
		if !utf8.Valid(source) {
			return nil, fmt.Errorf("E_MODULE: %s is not UTF-8", entry.Name())
		}
		if bytes.ContainsAny(source, "\x1d\x1e\x1f") {
			return nil, fmt.Errorf("E_MODULE: %s contains reserved control bytes", entry.Name())
		}
		if count > 0 {
			packed.WriteByte(29)
		}
		count++
		packed.Write(source)
		packed.WriteByte('\n')
	}
	if count == 0 {
		return nil, fmt.Errorf("E_MODULE: project has no .amber files")
	}
	return packed.Bytes(), nil
}

func readProjectPolicy(path string) (string, error) {
	data, err := os.ReadFile(path)
	if err != nil {
		return "", err
	}
	var policy projectPolicy
	if err := json.Unmarshal(data, &policy, json.RejectUnknownMembers(true)); err != nil {
		return "", fmt.Errorf("invalid policy.json: %w", err)
	}
	if len(policy.Layers) == 0 {
		return "", fmt.Errorf("policy.json must contain a nonempty layers object")
	}
	knownEffects := map[string]bool{
		"Clock": true, "Random": true, "Storage": true, "Network": true,
		"Process": true, "Schedule": true, "Foreign": true,
	}
	names := make([]string, 0, len(policy.Layers))
	for name := range policy.Layers {
		names = append(names, name)
	}
	sort.Strings(names)
	var canonical strings.Builder
	for _, name := range names {
		rule := policy.Layers[name]
		if !layerIdentifier.MatchString(name) || rule.DependsOn == nil || rule.Effects == nil {
			return "", fmt.Errorf("invalid policy for layer %q", name)
		}
		if err := checkPolicyList(name, "depends_on", rule.DependsOn, func(dependency string) bool {
			_, ok := policy.Layers[dependency]
			return ok
		}); err != nil {
			return "", err
		}
		if err := checkPolicyList(name, "effects", rule.Effects, func(effect string) bool {
			return knownEffects[effect]
		}); err != nil {
			return "", err
		}
		fmt.Fprintf(&canonical, "%s\t%s\t%s\n", name, policyWords(rule.DependsOn), policyWords(rule.Effects))
	}
	return canonical.String(), nil
}

func checkPolicyList(layer, field string, values []string, valid func(string) bool) error {
	seen := make(map[string]bool, len(values))
	for _, value := range values {
		if !valid(value) || seen[value] {
			return fmt.Errorf("invalid or repeated %s value %q for layer %q", field, value, layer)
		}
		seen[value] = true
	}
	return nil
}

func policyWords(values []string) string {
	if len(values) == 0 {
		return ""
	}
	sort.Strings(values)
	return strings.Join(values, " ") + " "
}
