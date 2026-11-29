package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
)

func TestVerifiedCompiler(t *testing.T) {
	if _, err := exec.LookPath("z3"); err != nil {
		if os.Getenv("AMBER_REQUIRE_Z3") == "1" {
			t.Fatal(err)
		}
		t.Skip("Z3 is required for the verified core tests")
	}
	root, err := filepath.Abs("..")
	if err != nil {
		t.Fatal(err)
	}
	work := t.TempDir()
	compiler := filepath.Join(work, executable("amber"))
	if err := bootstrap(root, compiler); err != nil {
		t.Fatal(err)
	}
	invoke := func(t *testing.T, message string, args ...string) {
		t.Helper()
		cmd := exec.Command(compiler, args...)
		cmd.Dir = root
		out, err := cmd.CombinedOutput()
		if message == "" {
			if err != nil {
				t.Fatalf("amber %v failed: %v\n%s", args, err, out)
			}
		} else if err == nil || !strings.Contains(string(out), message) {
			t.Fatalf("amber %v returned %v\n%s; expected failure containing %q", args, err, out, message)
		}
	}

	t.Run("contracts reject a bad body and bad external input", func(t *testing.T) {
		example := filepath.Join(root, "examples", "verified", "ledger.amber")
		source := filepath.Join(work, "ledger.go")
		invoke(t, "", example, source)
		binary := filepath.Join(work, executable("ledger"))
		if err := command(root, "go", "build", "-o", binary, source); err != nil {
			t.Fatal(err)
		}
		call(t, binary, `{"function":"debit","args":[100,25]}`, "75", false)
		call(t, binary, `{"function":"debit_or_keep","args":[4,5]}`, "4", false)
		call(t, binary, `{"function":"debit","args":[4,5]}`, "argument violates refinement or precondition", true)
		call(t, binary, `{"function":"debit","args":[false,5]}`, "argument 1 must be Int", true)
		call(t, binary, `{"function":"debit","args":[1e2,5]}`, "argument 1 must be Int", true)
		badSource := filepath.Join(work, "bad-ledger.amber")
		data := readFile(t, example)
		writeFile(t, badSource, strings.Replace(data, "return balance - amount;", "return balance + amount;", 1))
		invoke(t, "contract or call obligation failed for debit", "check", badSource)
		writeFile(t, badSource, strings.Replace(data, "balance >= amount { debit", "balance < amount { debit", 1))
		invoke(t, "contract or call obligation failed for debit_or_keep", "check", badSource)
	})

	t.Run("enum proofs preserve nested refinements and runtime payloads", func(t *testing.T) {
		example := filepath.Join(root, "examples", "verified", "outcome.amber")
		invoke(t, "", "check", filepath.Join(root, "examples", "billing", "ledger.amber"))
		generated := filepath.Join(work, "outcome.go")
		invoke(t, "", example, generated)
		binary := filepath.Join(work, executable("outcome"))
		if err := command(root, "go", "build", "-o", binary, generated); err != nil {
			t.Fatal(err)
		}
		call(t, binary, `{"function":"issue","args":[42]}`, `{"tag":"Paid","values":[{"tag":"Issued","values":[42,true]}]}`, false)
		call(t, binary, `{"function":"credited","args":[{"tag":"Paid","values":[{"tag":"Issued","values":[42,true]}]}]}`, "42", false)
		call(t, binary, `{"function":"credited","args":["Declined"]}`, "0", false)
		call(t, binary, `{"function":"credited","args":[{"tag":"Paid","values":[{"tag":"Issued","values":[0,true]}]}]}`, "argument violates refinement", true)
		call(t, binary, `{"function":"credited","args":[{"tag":"Paid","values":[{"tag":"Issued","values":[42]}]}]}`, "expected 2 arguments, got 1", true)

		data := readFile(t, example)
		mutant := filepath.Join(work, "bad-enum.amber")
		writeFile(t, mutant, strings.Replace(data, "Declined => 0,", "", 1))
		invoke(t, "non-exhaustive match, missing Declined", "check", mutant)
		writeFile(t, mutant, strings.Replace(data, "Declined => 0,", "Declined => 0, Declined => 1,", 1))
		invoke(t, "duplicate match arm Declined", "check", mutant)
		writeFile(t, mutant, strings.Replace(data, "Issued(amount, active) =>", "Issued(amount) =>", 1))
		invoke(t, "variant pattern arity mismatch", "check", mutant)
		writeFile(t, mutant, strings.Replace(data, "return Outcome.Paid(Receipt.Issued(amount, true));", "return Outcome.Paid(Receipt.Issued(0, true));", 1))
		invoke(t, "contract or call obligation failed for issue", "check", mutant)
		writeFile(t, mutant, "module demo layer domain; enum Loop { Again(Loop), Done }")
		invoke(t, "recursive enum payload type Loop", "check", mutant)
		writeFile(t, mutant, "module demo layer domain; enum Left { A } enum Right { A } fn wrong() -> Left effects {} { return Right.A; }")
		invoke(t, "expected Left, got Right", "check", mutant)
	})

	t.Run("typed holes report expected types, visible values, and allowed effects", func(t *testing.T) {
		source := filepath.Join(work, "hole.amber")
		writeFile(t, source, `module demo layer core;
type Balance = Int where self >= 0;
fn keep(balance: Balance) -> Balance effects {Storage} {
    let seen = sim.load(0);
    return ?implementation;
}`)
		invoke(t, "E_HOLE: unfilled hole ?implementation\nexpected type: Balance\nscope: {seen: Int, balance: Balance}\nallowed effects: {Storage}", "check", source)
		writeFile(t, source, `module demo layer core;
fn claim(n: Int) -> Bool effects {Storage} requires (?floor) < n; { return true; }`)
		invoke(t, "E_HOLE: unfilled hole ?floor\nexpected type: Int\nscope: {n: Int}\nallowed effects: {}", "check", source)
		writeFile(t, source, `module demo layer core;
fn flag(n: Int) -> Bool effects {} { return n == ?target; }`)
		invoke(t, "E_HOLE: unfilled hole ?target\nexpected type: Int", "check", source)
	})

	t.Run("projects resolve module namespaces and enforce architecture policy", func(t *testing.T) {
		project := t.TempDir()
		ledgerFile := filepath.Join(project, "z-ledger.amber")
		checkoutFile := filepath.Join(project, "a-checkout.amber")
		policyFile := filepath.Join(project, "policy.json")
		ledger := readFile(t, filepath.Join(root, "examples", "billing", "ledger.amber"))
		ledger += "\nprivate fn hidden() -> Int effects {} { return 1; }\n"
		const checkout = `module checkout layer application;
type Balance = Int where self > 10;
enum Receipt { Paid(ledger.Balance), Declined }
fn status() -> Int effects {} { return 1; }
fn charge(balance: ledger.Balance, amount: ledger.Amount) -> Receipt
    effects {}
    ensures match result {
        Paid(net) => net == balance - amount,
        Declined => balance < amount,
    };
{
    return if ledger.status(balance, amount) == ledger.PaymentStatus.Settled {
        Receipt.Paid(ledger.debit(balance, amount))
    } else { Receipt.Declined };
}
fn reset() -> ledger.PaymentStatus effects {} { return ledger.PaymentStatus.InsufficientFunds; }
fn write() -> Bool effects {Storage} { let saved = sim.save(1, status()); return saved; }
`
		const policy = `{"layers":{"domain":{"depends_on":[],"effects":[]},"application":{"depends_on":["domain"],"effects":["Storage"]}}}`
		writeFile(t, ledgerFile, ledger)
		writeFile(t, checkoutFile, checkout)
		writeFile(t, policyFile, policy)

		generated := filepath.Join(work, "project.go")
		invoke(t, "", project, generated)
		binary := filepath.Join(work, executable("project"))
		if err := command(root, "go", "build", "-o", binary, generated); err != nil {
			t.Fatal(err)
		}
		call(t, binary, `{"function":"checkout.charge","args":[100,25]}`, `{"tag":"Paid","values":[75]}`, false)
		call(t, binary, `{"function":"checkout.charge","args":[4,5]}`, `"Declined"`, false)
		call(t, binary, `{"function":"checkout.reset","args":[]}`, `"InsufficientFunds"`, false)
		call(t, binary, `{"function":"checkout.status","args":[]}`, "1", false)
		call(t, binary, `{"function":"checkout.write","args":[]}`, "true", false)
		call(t, binary, `{"function":"ledger.debit","args":[100,25]}`, "75", false)
		call(t, binary, `{"function":"ledger.hidden","args":[]}`, "unknown function", true)

		baseline := filepath.Join(work, "project.baseline")
		invoke(t, "", "snapshot", project, baseline)
		writeFile(t, policyFile, strings.Replace(policy, `"Storage"`, `"Storage","Clock"`, 1))
		invoke(t, "baseline mismatch", "gate", project, baseline)
		writeFile(t, policyFile, strings.Replace(policy, `["domain"]`, "[]", 1))
		invoke(t, "E_ARCHITECTURE: layer application cannot depend on domain", "check", project)
		writeFile(t, checkoutFile, "module checkout layer application; fn bypass() -> Int effects {} { return ledger.debit(5, 1); }")
		invoke(t, "E_ARCHITECTURE: layer application cannot depend on domain", "check", project)
		writeFile(t, checkoutFile, checkout)
		writeFile(t, policyFile, strings.Replace(policy, `["Storage"]`, "[]", 1))
		invoke(t, "E_EFFECT: layer application does not allow Storage", "check", project)
		writeFile(t, policyFile, strings.Replace(policy, `["domain"]`, `["domain","domain"]`, 1))
		invoke(t, "E_POLICY: invalid or repeated depends_on value", "check", project)

		writeFile(t, policyFile, policy)
		writeFile(t, checkoutFile, checkout+"\nfn sneaky() -> Int effects {} { return ledger.hidden(); }\n")
		invoke(t, "E_MODULE: private function ledger.hidden", "check", project)
		writeFile(t, checkoutFile, checkout+"\nfn mix(x: Balance) -> ledger.Balance effects {} { return x; }\n")
		invoke(t, "expected ledger.Balance, got checkout.Balance", "check", project)
		writeFile(t, checkoutFile, checkout+"\nmodule second layer domain;\n")
		invoke(t, "E_MODULE: expected exactly one module declaration per file", "check", project)
		writeFile(t, checkoutFile, strings.Replace(checkout, "module checkout", "module ledger", 1))
		invoke(t, "E_MODULE: duplicate module ledger", "check", project)
	})

	testContractAnalysis(t, root, work, compiler, invoke)
	testSimulationEffects(t, root, compiler, invoke)
	testSimulationScenarios(t, root, compiler, invoke)
	testStorageFaults(t, root, compiler, invoke)
	testParallel(t, root, compiler, invoke)
	testDistributed(t, root, compiler, invoke)
	testFileWorkflow(t, root, compiler, invoke)
	indexedWorkflow(t, root, invoke)
	linearWorkflow(t, root, invoke)
	foreignWorkflow(t, root, compiler, invoke)
	translationWorkflow(t, root, invoke)

	t.Run("gate catches the review's fee regression and preserves its output", func(t *testing.T) {
		source := filepath.Join(work, "fee.amber")
		baseline := filepath.Join(work, "fee.approved")
		out := filepath.Join(work, "fee.go")
		const fee = `module fees layer application;
fn fee() -> Int effects {} { return 100; }
property fee_is_correct() effects {} {
    cases 1;
    expect fee() == 100;
}
`
		writeFile(t, source, fee)
		invoke(t, "", "snapshot", source, baseline)
		invoke(t, "", "gate", source, baseline, out)
		approvedArtifact := readFile(t, out)

		writeFile(t, source, strings.Replace(fee, "return 100", "return 200", 1))
		invoke(t, "property failed: fee_is_correct", "gate", source, baseline, out)
		if readFile(t, out) != approvedArtifact {
			t.Fatal("failed gate changed the existing output")
		}

		writeFile(t, source, strings.Split(fee, "property ")[0])
		invoke(t, "baseline mismatch", "gate", source, baseline, out)
		writeFile(t, source, strings.Replace(fee, "return 100", "return helper()", 1)+
			"private fn helper() -> Int effects {} { return 100; }\n")
		invoke(t, "", "gate", source, baseline, out)
		binary := filepath.Join(work, executable("fee"))
		if err := command(root, "go", "build", "-o", binary, out); err != nil {
			t.Fatal(err)
		}
		call(t, binary, `{"function":"helper","args":[]}`, "unknown function", true)
	})

	t.Run("go packages run verified storage and reject a broken frame condition", func(t *testing.T) {
		example := filepath.Join(root, "examples", "verified", "storage.amber")
		library := t.TempDir()
		generated := filepath.Join(library, "generated.go")
		invoke(t, "", "package", example, "storageexample", generated)
		writeFile(t, filepath.Join(library, "go.mod"), "module storageexample\n\ngo 1.27.0\n\n"+
			"require github.com/a-kaibu/amber v0.0.0\n"+
			"replace github.com/a-kaibu/amber => "+strconv.Quote(filepath.ToSlash(root))+"\n")
		writeFile(t, filepath.Join(library, "storage_test.go"), `
package storageexample
import (
  "testing"
  amber "github.com/a-kaibu/amber/bootstrap/runtime"
)
func TestStorage(t *testing.T) {
  state := amber.NewStorage()
  key, value, other := amber.Integer("1"), amber.Integer("100"), amber.Integer("2")
  state.Save(other, amber.Integer("50"))
  got, err := Amber_write_and_read(state, key, value, other)
  if err != nil || got.String() != "100" || state.Load(other).String() != "50" {
    t.Fatalf("got %v, err %v, other %v", got, err, state.Load(other))
  }
  if _, err := Amber_write_and_read(state, key, value, key); err == nil {
    t.Fatal("go wrapper accepted aliasing keys")
  }
  if _, err := Amber_write_and_read(nil, key, value, other); err == nil {
    t.Fatal("go wrapper accepted nil storage")
  }
}
`)
		if err := command(library, "go", "test", "./..."); err != nil {
			t.Fatal(err)
		}
		badSource := filepath.Join(work, "bad-storage.amber")
		writeFile(t, badSource, strings.Replace(readFile(t, example), "sim.save(key, amount)", "sim.save(other, amount)", 1))
		invoke(t, "contract or call obligation failed for write_and_read", "check", badSource)
	})
}

func call(t *testing.T, binary, input, expected string, fail bool) {
	t.Helper()
	cmd := exec.Command(binary)
	cmd.Stdin = strings.NewReader(input)
	out, err := cmd.CombinedOutput()
	if fail {
		if err != nil && strings.Contains(string(out), expected) {
			return
		}
	} else if err == nil && strings.TrimSpace(string(out)) == expected {
		return
	}
	t.Fatalf("input %q returned %v, output %q; expected %q (failure: %t)", input, err, out, expected, fail)
}

func readFile(t *testing.T, path string) string {
	t.Helper()
	value, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	return string(value)
}

func writeFile(t *testing.T, path, value string) {
	t.Helper()
	if err := os.WriteFile(path, []byte(value), 0o600); err != nil {
		t.Fatal(err)
	}
}
