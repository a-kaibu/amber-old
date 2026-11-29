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

func validQualifiedName(name string) bool {
	module, member, qualified := strings.Cut(name, ".")
	return layerIdentifier.MatchString(module) && (!qualified || layerIdentifier.MatchString(member))
}

func readCompilerInput(path string) ([]byte, error) {
	return readProjectInput(path, false)
}

func readProjectInput(path string, includeTests bool) ([]byte, error) {
	return packProjectInput(path, includeTests, os.ReadFile)
}

func packProjectInput(path string, includeTests bool, read func(string) ([]byte, error)) ([]byte, error) {
	info, err := os.Stat(path)
	if err != nil {
		return nil, err
	}
	if !info.IsDir() {
		if isTestSource(filepath.Base(path)) {
			return nil, fmt.Errorf("E_TEST_FILE: select the owning implementation file or directory")
		}
		if !includeTests {
			if filepath.Ext(path) == ".amber" {
				return readProjectSource(path, read)
			}
			return read(path)
		}
		var packed bytes.Buffer
		source, err := readProjectSource(path, read)
		if err != nil {
			return nil, err
		}
		packed.Write(source)
		if err := appendTestSources(&packed, path, read); err != nil {
			return nil, err
		}
		return packed.Bytes(), nil
	}

	policy, err := readProjectPolicy(filepath.Join(path, "policy.json"), read)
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
	if includeTests {
		for _, entry := range entries {
			if isTestSource(entry.Name()) {
				owner := filepath.Join(path, testOwner(entry.Name()))
				if info, err := os.Lstat(owner); err != nil || !info.Mode().IsRegular() {
					return nil, fmt.Errorf("E_TEST_FILE: %s has no implementation file %s", entry.Name(), filepath.Base(owner))
				}
			}
		}
	}
	for _, entry := range entries {
		if filepath.Ext(entry.Name()) != ".amber" || isTestSource(entry.Name()) {
			continue
		}
		if !entry.Type().IsRegular() {
			return nil, fmt.Errorf("E_MODULE: %s must be a regular file", entry.Name())
		}
		sourcePath := filepath.Join(path, entry.Name())
		source, err := readProjectSource(sourcePath, read)
		if err != nil {
			return nil, err
		}
		if count > 0 {
			packed.WriteByte(29)
		}
		count++
		packed.Write(source)
		packed.WriteByte('\n')
		if includeTests {
			if err := appendTestSources(&packed, sourcePath, read); err != nil {
				return nil, err
			}
		}
	}
	if count == 0 {
		return nil, fmt.Errorf("E_MODULE: project has no .amber files")
	}
	return packed.Bytes(), nil
}

func isTestSource(name string) bool {
	return strings.HasSuffix(name, "_test.amber")
}

func testOwner(name string) string {
	if stem, ok := strings.CutSuffix(name, "_sim_test.amber"); ok {
		return stem + ".amber"
	}
	return strings.TrimSuffix(name, "_test.amber") + ".amber"
}

func readProjectSource(path string, read func(string) ([]byte, error)) ([]byte, error) {
	source, err := read(path)
	if err != nil {
		return nil, err
	}
	source = bytes.TrimPrefix(source, []byte("\xef\xbb\xbf"))
	if !utf8.Valid(source) {
		return nil, fmt.Errorf("E_MODULE: %s is not UTF-8", filepath.Base(path))
	}
	if bytes.ContainsAny(source, "\x1c\x1d\x1e\x1f") {
		return nil, fmt.Errorf("E_MODULE: %s contains reserved control bytes", filepath.Base(path))
	}
	return source, nil
}

func appendTestSources(packed *bytes.Buffer, implementation string, read func(string) ([]byte, error)) error {
	stem := strings.TrimSuffix(implementation, ".amber")
	for _, suffix := range []string{"_test.amber", "_sim_test.amber"} {
		path := stem + suffix
		if testOwner(filepath.Base(path)) != filepath.Base(implementation) {
			continue
		}
		info, err := os.Lstat(path)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return err
		}
		if !info.Mode().IsRegular() {
			return fmt.Errorf("E_TEST_FILE: %s must be a regular file", filepath.Base(path))
		}
		source, err := readProjectSource(path, read)
		if err != nil {
			return err
		}
		packed.WriteByte('\n')
		packed.WriteByte(28)
		packed.Write(source)
		packed.WriteByte('\n')
	}
	return nil
}

func readProjectPolicy(path string, read func(string) ([]byte, error)) (string, error) {
	data, err := read(path)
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
