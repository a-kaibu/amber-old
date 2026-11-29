//go:build !js || !wasm

package runtime

import (
	"bytes"
	"crypto/sha256"
	json "encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"strconv"
	"strings"
)

type patchCandidate struct {
	Function string `json:"function"`
	Expected string `json:"expected_body_hash"`
	Body     string `json:"body"`
}

type patchBodySpan struct {
	start, end int
	hash       string
}

func patchCommand(compile func(String) String, gate, locate func(String, String) String, args []string) {
	if len(args) < 2 {
		Fail("usage: amber patch PROJECT CANDIDATE --baseline FILE [--write], or amber patch PROJECT --body-hash FUNCTION")
	}
	project := filepath.Clean(args[0])
	if args[1] == "--body-hash" && len(args) == 3 {
		if !validQualifiedName(args[2]) {
			Fail("E_PATCH: expected a function name")
		}
		files := capturePatchProject(project)
		_, span := locatePatchTarget(files, args[2], locate)
		fmt.Print(simulationJSON(map[string]any{"function": args[2], "body_hash": span.hash}))
		return
	}
	flags := simulationFlags("patch")
	baseline := flags.String("baseline", "", "approved Amber baseline")
	write := flags.Bool("write", false, "write the verified replacement")
	parseSimulationFlags(flags, args[2:])
	if *baseline == "" {
		Fail("E_PATCH: --baseline is required")
	}
	var candidate patchCandidate
	if err := json.Unmarshal(readPatchFile(args[1]), &candidate, json.RejectUnknownMembers(true)); err != nil ||
		!validQualifiedName(candidate.Function) || len(candidate.Expected) != sha256.Size*2 || candidate.Body == "" {
		Fail("E_PATCH: expected function, expected_body_hash and body")
	}
	if *write {
		unlock := lockPatchProject(project)
		defer unlock()
	}
	approved := readPatchFile(*baseline)
	original := capturePatchProject(project)
	path, span := locatePatchTarget(original, candidate.Function, locate)
	if span.hash != candidate.Expected {
		Fail("E_STALE_PATCH: body changed for " + candidate.Function + " (actual_body_hash " + span.hash + ")")
	}
	source := original[path]
	content := bytes.TrimPrefix(source, []byte("\xef\xbb\xbf"))
	if strings.ContainsAny(candidate.Body, "\x1c\x1d\x1e\x1f") {
		Fail("E_PATCH: replacement contains reserved control bytes")
	}
	body := strings.ReplaceAll(strings.ReplaceAll(candidate.Body, "\r\n", "\n"), "\r", "\n")
	if bytes.Contains(content, []byte("\r\n")) {
		body = strings.ReplaceAll(body, "\n", "\r\n")
	}
	replacement := decodePatchSpan(locate(body, ""), len(body))
	prefix := len(source) - len(content)
	updated := bytes.Join([][]byte{source[:prefix+span.start], []byte(body[replacement.start:replacement.end]), content[span.end:]}, nil)
	read := func(name string) ([]byte, error) {
		if name == path {
			return updated, nil
		}
		if data, found := original[name]; found {
			return data, nil
		}
		return nil, fmt.Errorf("E_CONCURRENT: project inputs changed while validating the patch")
	}
	withTests, err := packProjectInput(project, true, read)
	if err != nil {
		Fail(err.Error())
	}
	validateGate(compile, gate, string(withTests), string(approved))
	current := capturePatchProject(project)
	if !samePatchInputs(original, current) || !bytes.Equal(approved, readPatchFile(*baseline)) {
		Fail("E_CONCURRENT: project inputs changed while validating the patch")
	}
	if *write {
		info, err := os.Lstat(path)
		if err != nil || !info.Mode().IsRegular() {
			Fail("E_PATCH: expected a regular implementation file")
		}
		if err := atomicWrite(path, updated, info.Mode().Perm()); err != nil {
			Fail(err.Error())
		}
	}
	fmt.Print(simulationJSON(map[string]any{"function": candidate.Function, "written": *write, "body_hash": replacement.hash}))
}

func readPatchFile(path string) []byte {
	data, err := os.ReadFile(path)
	if err != nil {
		Fail(err.Error())
	}
	return data
}

func capturePatchProject(path string) map[string][]byte {
	files := make(map[string][]byte)
	_, err := packProjectInput(path, true, func(name string) ([]byte, error) {
		data, err := os.ReadFile(name)
		if err == nil {
			files[name] = data
		}
		return data, err
	})
	if err != nil {
		Fail(err.Error())
	}
	return files
}

func samePatchInputs(previous, current map[string][]byte) bool {
	if len(previous) != len(current) {
		return false
	}
	for path, before := range previous {
		after, found := current[path]
		if !found || !bytes.Equal(before, after) {
			return false
		}
	}
	return true
}

func locatePatchTarget(files map[string][]byte, name string, locate func(String, String) String) (string, patchBodySpan) {
	var target string
	var span patchBodySpan
	for path, source := range files {
		if filepath.Ext(path) != ".amber" || isTestSource(filepath.Base(path)) {
			continue
		}
		content := bytes.TrimPrefix(source, []byte("\xef\xbb\xbf"))
		if response := locate(string(content), name); response != "" {
			if target != "" {
				Fail("E_PATCH: ambiguous function " + name + "; qualify it with the module name")
			}
			target, span = path, decodePatchSpan(response, len(content))
		}
	}
	if target == "" {
		Fail("E_PATCH: unknown patch target " + name)
	}
	return target, span
}

func decodePatchSpan(value string, size int) patchBodySpan {
	fields := strings.SplitN(value, "\n", 3)
	if len(fields) != 3 {
		Fail("E_PATCH: compiler returned an invalid body span")
	}
	start, startErr := strconv.Atoi(fields[0])
	end, endErr := strconv.Atoi(fields[1])
	if startErr != nil || endErr != nil || start < 0 || end <= start || end > size {
		Fail("E_PATCH: compiler returned an invalid body span")
	}
	return patchBodySpan{start, end, fmt.Sprintf("%x", sha256.Sum256([]byte(fields[2])))}
}

func lockPatchProject(project string) func() {
	info, err := os.Stat(project)
	if err != nil {
		Fail(err.Error())
	}
	dir := project
	if !info.IsDir() {
		dir = filepath.Dir(project)
	}
	path := filepath.Join(dir, ".amber-patch.lock")
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if os.IsExist(err) {
		Fail("E_CONCURRENT: patch lock already exists at " + path)
	}
	if err != nil {
		Fail(err.Error())
	}
	if err := file.Close(); err != nil {
		os.Remove(path)
		Fail(err.Error())
	}
	return func() { os.Remove(path) }
}
