import json
from itertools import islice
from pathlib import Path
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch as mock_patch

import z3

from amber.certificates import audit, certify
from amber.compatibility import compare
from amber.faults import normalize_faults, scenario_faults
from amber.go import Emitter, compile_native
from amber.project import Project, read_json
from amber.proof_cache import ProofCache
from amber.properties import InputGenerator
from amber.runtime import Simulation
from amber.syntax import Problem
from amber.translation import validate_go
from amber.spec_check import analyze
from amber.verify import Domain, verify
from amber.workflow import guard, patch


EXAMPLE = Path(__file__).resolve().parents[1] / "examples" / "billing"
CERTIFIED = EXAMPLE.parent / "certified"
LINEAR = EXAMPLE.parent / "linear"
INDEXED = EXAMPLE.parent / "indexed"


class AmberTest(unittest.TestCase):
    def setUp(self):
        self.temp = TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        shutil.copytree(EXAMPLE, self.root, dirs_exist_ok=True)
        self.baseline = self.root / "baseline.json"

    def append(self, name, code):
        with (self.root / f"{name}.amber").open("a", encoding="utf-8") as file:
            file.write("\n" + code + "\n")

    def replace(self, name, old, new):
        path = self.root / f"{name}.amber"
        contents = path.read_text(encoding="utf-8")
        path.write_text(contents.replace(old, new, 1), encoding="utf-8")

    def candidate(self, body):
        target = "ledger.debit"
        state = Project(self.root, check_bodies=False).inspect()["functions"][target]
        return {"function": target, "expected_body_hash": state["body_hash"], "body": body}

    def gets(self, code, operation, *args, **kwargs):
        with self.assertRaises(Problem) as caught:
            operation(*args, **kwargs)
        data = caught.exception.data
        self.assertEqual(data["code"], code, data)
        return data

    def test_modular_contracts_and_environment(self):
        project = Project(self.root)
        report = verify(project)
        self.assertEqual(report, verify(project))
        self.assertEqual(report["functions"]["checkout.pay"]["externs"], ["sim.now", "sim.roll"])
        self.assertEqual(Simulation(project, 7).entry("ledger.settle", [4, 8])["result"], 4)
        self.gets("E_INPUT", Simulation(project, 7).entry, "ledger.debit", [4, 8])
        self.gets("E_INPUT", Simulation(project, 7).entry, "ledger.debit", [4, True])

    def test_strict_certificates_are_checked_without_solver_invocation(self):
        project = Project(CERTIFIED)
        certificate, report = certify(project, strict=True)
        self.assertEqual(report["total"], report["certified"])
        self.assertGreater(report["total"], 5)
        with mock_patch.object(z3.Solver, "check", side_effect=AssertionError("audit invoked the solver")):
            self.assertEqual(audit(project, certificate, strict=True), report)

    def test_independent_kernel_rejects_forged_sat_and_unsat_evidence(self):
        project = Project(CERTIFIED)
        certificate, _ = certify(project, strict=True)
        diagnostic = certificate["queries"]["function:ledger.debit"]
        sat = next(query for query in diagnostic if query["expected"] == "sat")
        key = next(name for name in sat["proof"] if name.endswith(":amount"))
        original = sat["proof"][key]
        sat["proof"][key] = 0
        self.gets("E_CERTIFICATE", audit, project, certificate, strict=True)
        sat["proof"][key] = original
        unsat = next(query for query in diagnostic if query["expected"] == "unsat")
        unsat["proof"].append([])
        self.gets("E_CERTIFICATE", audit, project, certificate, strict=True)

    def test_certificate_is_bound_to_implementation_even_if_contracts_match(self):
        path = self.root / "certified"
        shutil.copytree(CERTIFIED, path)
        certificate, _ = certify(Project(path), strict=True)
        file = path / "ledger.amber"
        file.write_text(file.read_text(encoding="utf-8").replace(
            "return balance - amount;", "let net = balance - amount; return net;", 1,
        ), encoding="utf-8")
        self.gets("E_CERTIFICATE_BINDING", audit, Project(path), certificate, strict=True)

    def test_partial_certificates_report_unproved_obligations_instead_of_passing_strict_gate(self):
        self.append("ledger", """
            fn square(value: Int) -> Int effects {}
                ensures result >= 0;
            { return value * value; }
        """)
        project = Project(self.root)
        certificate, report = certify(project)
        self.assertGreater(report["total"], report["certified"])
        self.assertTrue(any(item["subject"] == "function:ledger.square" for item in report["unproved"]))
        self.assertEqual(audit(project, certificate), report)
        self.gets("E_UNCERTIFIED", audit, project, certificate, strict=True)

    def test_strict_billing_audit_checks_all_obligations_without_solver(self):
        project = Project(self.root)
        certificates, report = certify(project, strict=True)
        self.assertEqual(report, {"certified": 47, "total": 47, "unproved": []})
        with mock_patch.object(z3.Solver, "check", side_effect=AssertionError("audit invoked the solver")):
            self.assertEqual(audit(project, certificates, strict=True), report)

    def test_certificate_rejects_invalid_payload_witness(self):
        self.append("ledger", """
            enum Envelope { Present(Amount) }
            fn unwrap(envelope: Envelope) -> Amount effects {} {
                return match envelope { Present(value) => value, };
            }
        """)
        project = Project(self.root)
        certificates, _ = certify(project, strict=True)
        witness = certificates["queries"]["function:ledger.unwrap"][0]["proof"]["model"]
        payload = next(value for name, value in witness.items() if name.endswith(":input:envelope"))
        self.assertGreater(payload["fields"][0], 0)
        payload["fields"][0] = 0
        self.gets("E_CERTIFICATE", audit, project, certificates, strict=True)

    def test_certificate_rejects_incomplete_external_witness_cover(self):
        project = Project(self.root)
        certificates, _ = certify(project, strict=True)
        theorem = next(query for query in certificates["queries"]["function:adapter.count_flags"]
                       if query["kind"] == "foreign_contract")
        self.assertGreaterEqual(len(theorem["proof"]["instances"]), 2)
        theorem["proof"]["instances"] = [0]
        self.gets("E_CERTIFICATE", audit, project, certificates, strict=True)

    def test_all_billing_obligations_are_reused_from_checked_cache(self):
        project = Project(self.root)
        cache_dir = self.root / "proof-cache"
        expected = verify(project, cache=ProofCache(cache_dir))
        warm = ProofCache(cache_dir)
        with mock_patch.object(z3.Solver, "check", side_effect=AssertionError("warm cache invoked the solver")):
            self.assertEqual(verify(project, cache=warm), expected)
        self.assertEqual(warm.hits, 47)

    def linear_project(self, extra):
        path = self.root / "linear"
        shutil.copytree(LINEAR, path, dirs_exist_ok=True)
        with (path / "checkout.amber").open("a", encoding="utf-8") as file:
            file.write("\n" + extra)
        return Project(path)

    def protocol_project(self, old, new, extra=""):
        path = self.root / "protocol"
        shutil.copytree(LINEAR, path, dirs_exist_ok=True)
        source = path / "transaction.amber"
        original = source.read_text(encoding="utf-8")
        source.write_text(original.replace(old, new, 1) + "\n" + extra, encoding="utf-8")
        return path

    def test_protocol_proves_reachability_and_action_availability(self):
        project = Project(LINEAR)
        report = verify(project)["protocols"]["transaction.Payment"]
        self.assertEqual(report["reachable"], ["Cancelled", "Committed", "Open"])
        self.assertEqual(report["terminals"], ["Cancelled", "Committed"])
        self.assertEqual(report["forbidden"], ["Invalid"])
        self.assertEqual(len(report["availability_obligations"]), 3)
        artifact, _ = certify(project, strict=True)
        with mock_patch.object(z3.Solver, "check", side_effect=AssertionError("audit invoked the solver")):
            self.assertEqual(audit(project, artifact, strict=True)["certified"], 17)

    def test_protocol_counterexample_identifies_path_to_forbidden_state(self):
        path = self.protocol_project("transition cancel: Open -> Cancelled;",
                                     """transition cancel: Open -> Cancelled;
    transition corrupt: Open -> Invalid;""",
                                     "fn corrupt(token: Open) -> Invalid effects {} { return match token { Pending(id) => Invalid.Broken(id) }; }")
        data = self.gets("E_PROTOCOL_SAFETY", Project, path)
        self.assertEqual(data["trace"], [{"from": "Open", "action": "transaction.corrupt", "to": "Invalid"}])

    def test_protocol_counterexamples_expose_deadlock_and_infinite_cycle(self):
        path = self.protocol_project("forbid { Invalid }",
                                     "transition corrupt: Open -> Invalid;",
                                     "fn corrupt(token: Open) -> Invalid effects {} { return match token { Pending(id) => Invalid.Broken(id) }; }")
        data = self.gets("E_PROTOCOL_DEADLOCK", Project, path)
        self.assertEqual(data["trace"][-1]["to"], "Invalid")
        path = self.protocol_project("transition cancel: Open -> Cancelled;",
                                     """transition cancel: Open -> Cancelled;
    transition retry: Open -> Open;""",
                                     "fn retry(token: Open) -> Open effects {} { return token; }")
        data = self.gets("E_PROTOCOL_LIVENESS", Project, path)
        self.assertEqual(data["cycle"], [{"from": "Open", "action": "transaction.retry", "to": "Open"}])

    def test_protocol_rejects_unregistered_constructor_and_wrong_transition_type(self):
        path = self.protocol_project("forbid { Invalid }", "forbid { Invalid }",
                                     "fn bypass(id: Int) -> Committed effects {} { return Committed.Receipt(id); }")
        self.gets("E_PROTOCOL_ACTION", Project, path)
        path = self.protocol_project("transition commit: Open -> Committed;",
                                     "transition commit: Open -> Cancelled;")
        problem = self.gets("E_PROTOCOL_ACTION", Project, path)
        self.assertIn("must return transaction.Cancelled", problem["message"])

    def test_protocol_checks_enabled_actions_from_every_legal_token(self):
        path = self.protocol_project(
            "fn commit(ticket: Open) -> Committed effects {}",
            "fn commit(ticket: Open) -> Committed effects {} requires match ticket { Pending(id) => id >= 0 };",
        )
        source = path / "transaction.amber"
        text = source.read_text(encoding="utf-8")
        source.write_text(text.replace(
            "fn cancel(ticket: Open) -> Cancelled effects {}",
            "fn cancel(ticket: Open) -> Cancelled effects {} requires match ticket { Pending(id) => id < -1 };",
        ), encoding="utf-8")
        client = path / "checkout.amber"
        client.write_text("module checkout layer application;", encoding="utf-8")
        data = self.gets("E_PROTOCOL_DISABLED", verify, Project(path))
        self.assertEqual(data["state"], "transaction.Open")
        self.assertEqual(data["counterexample"]["token"], {"tag": "Pending", "values": ["-1"]})

    def test_protocol_declarations_are_protected_by_baseline(self):
        approved = Project(LINEAR).baseline()
        candidate = Project(self.protocol_project("forbid { Invalid }", "forbid { }"))
        diagnostic = self.gets("E_BASELINE", guard, candidate, approved)
        self.assertEqual(diagnostic["changes"], {"protocols": ["transaction.Payment"]})

    def indexed_project(self, extra):
        path = self.root / "indexed"
        shutil.copytree(INDEXED, path, dirs_exist_ok=True)
        with (path / "series.amber").open("a", encoding="utf-8") as file:
            file.write("\n" + extra)
        return Project(path)

    def test_value_indexed_types_feed_fixed_length_vector_access(self):
        project = Project(INDEXED)
        report = verify(project)
        self.assertIn("index", [item["kind"] for item in report["functions"]["series.nth<Int>"]["obligations"]])
        simulation = Simulation(project, 1)
        self.assertEqual(simulation.entry("series.final_sample", [])["result"], 30)
        for index, value in enumerate((10, 20, 30)):
            self.assertEqual(simulation.entry("series.sample", [index])["result"], value)
        self.gets("E_INPUT", simulation.entry, "series.sample", [3])
        self.gets("E_INPUT", simulation.entry, "series.sample", [-1])
        self.gets("E_INPUT", simulation.entry, "series.last_index", [0])
        contract = project.contract("series.last_index")
        self.assertEqual(contract["indices"]["result"]["value"], "length")

    def test_dependent_bounds_use_only_earlier_integer_arguments(self):
        self.gets("E_NAME", self.indexed_project, """
            fn bad(index: Index<length>, length: Int) -> Int effects {} { return index; }
        """)
        self.gets("E_TYPE", self.indexed_project, """
            fn bad(enabled: Bool, index: Index<enabled>) -> Int effects {} { return index; }
        """)
        project = self.indexed_project("""
            fn shift(length: Int, index: Index<length - 1>) -> Index<length> effects {} {
                return index + 1;
            }
        """)
        verify(project)
        self.assertEqual(Simulation(project, 1).entry("series.shift", [10, 8])["result"], 9)

    def test_wrong_dependent_return_and_call_are_rejected(self):
        project = self.indexed_project("""
            fn invalid(length: Int) -> Index<length> effects {} requires length > 0; {
                return length;
            }
        """)
        error = self.gets("E_POSTCONDITION", verify, project)
        self.assertGreater(int(error["counterexample"]["length"]), 0)
        project = self.indexed_project("""
            fn invalid(index: Int) -> Int effects {} { return sample(index); }
        """)
        error = self.gets("E_PRECONDITION", verify, project)
        self.assertNotIn(int(error["counterexample"]["index"]), range(3))

    def test_vector_index_requires_proof_and_empty_vector_cannot_be_read(self):
        project = self.indexed_project("""
            fn unchecked(values: Vector<Int, 2>, index: Int) -> Int effects {} {
                return at(values, index);
            }
        """)
        error = self.gets("E_INDEX", verify, project)
        self.assertEqual(error["length"], 2)
        self.assertNotIn(int(error["counterexample"]["index"]), range(2))
        self.gets("E_INDEX", self.indexed_project, """
            fn empty(values: Vector<Int, 0>) -> Int effects {} { return at(values, 0); }
        """)

    def test_vector_length_is_checked_at_construction_and_concatenation(self):
        self.gets("E_ARITY", self.indexed_project, """
            fn short() -> Vector<Int, 2> effects {} { return Vector::<Int, 2>.Items(7); }
        """)
        self.gets("E_TYPE", self.indexed_project, """
            fn incorrect(a: Vector<Int, 1>, b: Vector<Int, 1>) -> Vector<Int, 3> effects {} {
                return concat(a, b);
            }
        """)
        self.gets("E_VECTOR_LENGTH", self.indexed_project, """
            fn dynamic(n: Int, a: Vector<Int, n>) -> Int effects {} { return n; }
        """)
        project = self.indexed_project("""
            fn empty() -> Vector<Int, 0> effects {} {
                return concat(Vector::<Int, 0>.Items, Vector::<Int, 0>.Items);
            }
        """)
        verify(project)
        self.assertEqual(Simulation(project, 1).entry("series.empty", [])["result"], "Items")

    def test_dependent_indices_protected_by_baseline(self):
        project = Project(INDEXED)
        self.indexed_project("")
        path = self.root / "indexed" / "series.amber"
        source = path.read_text(encoding="utf-8")
        path.write_text(source.replace("Index<length>", "Index<length + 1>", 1), encoding="utf-8")
        change = self.gets("E_BASELINE", guard, Project(path.parent), project.baseline())
        self.assertEqual(change["changes"], {"contracts": ["series.last_index"]})

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for indexed vector execution")
    def test_native_vectors_validate_and_reject_wrong_dynamic_index(self):
        project = Project(INDEXED)
        source = Emitter(project).source()
        self.assertEqual(len(validate_go(project, source, strict=True)["validated"]), 5)
        changed = source.replace("vector.values[index.Int64()]",
                                 'vector.values[new(big.Int).Add(index, integer("3")).Int64()]', 1)
        self.assertNotEqual(changed, source)
        self.gets("E_GO_RUNTIME", validate_go, project, changed, strict=True)
        executable = self.root / "indexed.exe"
        compile_native(project, source, executable)
        native = subprocess.run([str(executable), "series.final_sample"], check=True, capture_output=True, timeout=10)
        self.assertEqual(json.loads(native.stdout), Simulation(project, 1).entry("series.final_sample", []))
        invalid = subprocess.run([str(executable), "series.sample", "3"], capture_output=True, timeout=10)
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn(b"precondition", invalid.stderr)

    def test_linear_typestate_and_ghost_inspection(self):
        project = Project(LINEAR)
        verify(project)
        self.assertTrue(project.linear("transaction.Open"))
        self.assertEqual(Simulation(project, 1).entry("checkout.pay", [42])["result"], 42)
        self.gets("E_LINEAR_BOUNDARY", Simulation(project, 1).entry, "transaction.begin", [42])
        self.gets("E_LINEAR_BOUNDARY", Simulation(project, 1).entry, "transaction.commit",
                  [{"tag": "Pending", "values": [42]}])
        self.assertFalse(Project(LINEAR, check_bodies=False).inspect()["functions"]["transaction.commit"]["entrypoint"])

    def test_linear_checker_rejects_duplicate_use_even_after_generic_specialization(self):
        data = self.gets("E_LINEAR_USED", self.linear_project, """
            fn duplicate<T>(value: T) -> Pair<T, T> effects {} {
                return Pair::<T, T>.Both(value, value);
            }
            fn break_payment(id: Int) -> Pair<transaction.Open, transaction.Open> effects {} {
                return duplicate::<transaction.Open>(transaction.begin(id));
            }
        """)
        self.assertEqual(data["value"], "value")

    def test_linear_checker_rejects_discarding_payload_or_short_circuit_consumption(self):
        data = self.gets("E_LINEAR_UNUSED", self.linear_project, """
            fn discard(ticket: Option<transaction.Open>) -> Int effects {} {
                return match ticket { None => 0, Some(opened) => 1, };
            }
        """)
        self.assertEqual(data["values"], ["opened"])
        self.gets("E_LINEAR_BRANCH", self.linear_project, """
            fn abandon(flag: Bool) -> Bool effects {} {
                let opened = transaction.begin(19);
                return flag && transaction.consume(transaction.commit(opened)) > 0;
            }
        """)

    def test_linear_checker_accepts_same_consumption_in_both_branches(self):
        project = self.linear_project("""
            fn choice(flag: Bool, id: Int) -> Int effects {} {
                let opened = transaction.begin(id);
                return if flag { transaction.consume(transaction.commit(opened)) }
                       else { transaction.consume(transaction.commit(opened)) + 1 };
            }
        """)
        verify(project)
        simulation = Simulation(project, 1)
        self.assertEqual(simulation.entry("checkout.choice", [True, 42])["result"], 42)
        self.assertEqual(simulation.entry("checkout.choice", [False, 42])["result"], 43)

    def test_linear_representation_is_private_and_recommit_is_a_type_error(self):
        self.gets("E_LINEAR_PRIVATE", self.linear_project, """
            fn fabricate() -> transaction.Open effects {} { return transaction.Open.Pending(1); }
        """)
        self.gets("E_LINEAR_PRIVATE", self.linear_project, """
            fn unpack(ticket: transaction.Open) -> Int effects {} {
                return match ticket { Pending(id) => id };
            }
        """)
        error = self.gets("E_TYPE", self.linear_project, """
            fn recommit(ticket: transaction.Committed) -> transaction.Committed effects {} {
                return transaction.commit(ticket);
            }
        """)
        self.assertEqual(error["expected_type"], "transaction.Open")

    def test_linear_checker_rejects_sharing_a_resource_across_parallel_lanes(self):
        path = self.root / "parallel-linear"
        shutil.copytree(LINEAR, path)
        policy_path = path / "policy.json"
        policy = read_json(policy_path)
        policy["layers"]["application"]["effects"] = ["Schedule"]
        policy_path.write_text(json.dumps(policy), encoding="utf-8")
        with (path / "checkout.amber").open("a", encoding="utf-8") as file:
            file.write("""
            fn duplicating() -> Pair<Int, Int> effects {Schedule} {
                let opened = transaction.begin(19);
                return parallel { return transaction.consume(transaction.commit(opened)); }
                        and { return transaction.consume(transaction.commit(opened)); };
            }
            """)
        error = self.gets("E_LINEAR_PARALLEL", Project, path)
        self.assertEqual(error["values"], ["opened"])

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for linear typestate execution")
    def test_native_linear_workflow_agrees_and_does_not_dispatch_linear_values(self):
        project = Project(LINEAR)
        source = Emitter(project).source()
        validation = validate_go(project, source, strict=True)
        self.assertEqual(len(validation["validated"]), 7)
        executable = self.root / "linear.exe"
        compile_native(project, source, executable)
        outcome = subprocess.run([str(executable), "checkout.pay", "42"], check=True, capture_output=True, timeout=10)
        self.assertEqual(json.loads(outcome.stdout), Simulation(project, 1).entry("checkout.pay", [42]))
        denied = subprocess.run([str(executable), "transaction.begin", "42"], capture_output=True, timeout=10)
        self.assertNotEqual(denied.returncode, 0)
        self.assertIn(b"unknown entry function", denied.stderr)

    def test_kernel_checks_linear_combination_weights(self):
        path = self.root / "certified"
        shutil.copytree(CERTIFIED, path)
        module = path / "ledger.amber"
        with module.open("a", encoding="utf-8") as file:
            file.write("""
            fn ordered(a: Int, b: Int, c: Int) -> Bool effects {}
                requires a <= b;
                requires b <= c;
                ensures result;
            { return a <= c; }
            """)
        project = Project(path)
        certificate, _ = certify(project, strict=True)
        proof = certificate["queries"]["function:ledger.ordered"][-1]["proof"]
        self.assertEqual(len(proof), 1)
        self.assertGreaterEqual(len(proof[0]), 3)
        proof[0][0][1] += 1
        self.gets("E_CERTIFICATE", audit, project, certificate, strict=True)

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_validation_accepts_equivalent_nonidentical_go(self):
        project = Project(CERTIFIED)
        verification = verify(project)
        source = Emitter(project).source()
        rewritten = source.replace("new(big.Int).Sub(v_balance, v_amount)",
                                   "new(big.Int).Add(v_balance, new(big.Int).Neg(v_amount))", 1)
        self.assertNotEqual(source, rewritten)
        report = validate_go(project, rewritten, strict=True)
        self.assertEqual(report["validated"], ["ledger.debit", "ledger.debit_or_keep"])
        self.assertEqual(report["unproved"], {})
        self.assertEqual(report["proofs"]["ledger.debit"]["amber_subject_hash"],
                         verification["functions"]["ledger.debit"]["subject_hash"])

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_validation_explains_arithmetic_and_call_mismatches(self):
        project = Project(CERTIFIED)
        verify(project)
        source = Emitter(project).source()
        changed = source.replace("new(big.Int).Sub(v_balance, v_amount)",
                                 "new(big.Int).Add(v_balance, v_amount)", 1)
        data = self.gets("E_GO_MISMATCH", validate_go, project, changed)
        self.assertEqual(data["function"], "ledger.debit")
        evidence = {key: int(value) for key, value in data["counterexample"].items()}
        self.assertGreater(evidence["amount"], 0)
        self.assertGreaterEqual(evidence["balance"], evidence["amount"])
        self.assertEqual(evidence["$amber_result"], evidence["balance"] - evidence["amount"])
        self.assertEqual(evidence["$go_result"], evidence["balance"] + evidence["amount"])
        changed = source.replace("f6_ledger_debit(rt, v_balance, v_amount)",
                                 "f6_ledger_debit(rt, v_amount, v_balance)", 1)
        data = self.gets("E_GO_MISMATCH", validate_go, project, changed)
        self.assertEqual(data["function"], "ledger.debit_or_keep")

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_validation_rejects_scaffold_and_type_changes(self):
        project = Project(CERTIFIED)
        source = Emitter(project).source()
        changed = source.replace("SetString(text, 10)", "SetString(text, 16)")
        self.assertNotEqual(changed, source)
        self.gets("E_GO_SCAFFOLD", validate_go, project, changed)
        changed = source.replace("return new(big.Int).Sub(v_balance, v_amount)", "return false", 1)
        self.gets("E_GO_TRANSLATION", validate_go, project, changed)
        self.gets("E_GO_TRANSLATION", validate_go, project, "//go:build ignore\n\n" + source)

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_validation_reports_foreign_boundary_and_full_coverage(self):
        project = Project(self.root)
        source = Emitter(project).source()
        report = validate_go(project, source, strict=True)
        self.assertIn("ledger.debit", report["validated"])
        self.assertIn("checkout.remaining", report["validated"])
        self.assertIn("ledger.settle", report["validated"])
        self.assertIn("checkout.pay", report["validated"])
        self.assertIn("effect_smt_hash", report["proofs"]["checkout.pay"])
        self.assertIn("replication.replication_recovers", report["validated"])
        self.assertIn("adapter.enabled_flags", report["validated"])
        self.assertIn("adapter.count_flags", report["validated"])
        self.assertEqual(report["proofs"]["adapter.count_flags"]["external_boundary"], "checked")
        self.assertIn("concurrency.racy_receipts", report["validated"])
        self.assertIn("effect_smt_hash", report["proofs"]["concurrency.racy_receipts"])
        self.assertEqual(report["unproved"], {})

    @unittest.skipUnless(shutil.which("go"), "Go parser required for foreign translation validation")
    def test_translation_rejects_foreign_symbol_argument_return_and_guard_changes(self):
        project = Project(self.root)
        source = Emitter(project).source()
        without_guard = "\n".join(line for line in source.splitlines()
                                  if "Foreign postcondition violation in adapter.count_flags" not in line)
        mutations = {
            "symbol": source.replace(".OnesCount64", ".LeadingZeros64", 1),
            "input": source.replace("host(v_mask.Uint64())", 'host(integer("0").Uint64())', 1),
            "result": source.replace("v_result := big.NewInt(int64(hostResult))",
                                     'v_result := new(big.Int).Add(big.NewInt(int64(hostResult)), integer("1"))', 1),
            "guard": without_guard + "\n",
        }
        for mutation, variant in mutations.items():
            with self.subTest(mutation=mutation):
                self.assertNotEqual(source, variant)
                data = self.gets("E_GO_FOREIGN", validate_go, project, variant)
                self.assertEqual(data["function"], "adapter.count_flags")
                if mutation != "symbol":
                    self.assertIn("$host_result", data["counterexample"])

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for scalar ABI translation validation")
    def test_translation_validates_checked_and_trusted_scalar_abi_conversions(self):
        (self.root / "go.mod").write_text("module example.test/bridge\n\ngo 1.18\n", encoding="utf-8")
        package = self.root / "probe"
        package.mkdir()
        (package / "probe.go").write_text("""
package probe
func Bool(value bool) bool { return value }
func Native(value int) int { return value }
func Signed(value int64) int64 { return value }
func Unsigned(value uint64) uint64 { return value }
""", encoding="utf-8")
        self.append("adapter", """
            extern go checked "example.test/bridge/probe" Bool fn echo_bool(v: Bool as bool) -> Bool as bool
                effects {Foreign} { ensures result == v; }
            extern go checked "example.test/bridge/probe" Native fn echo_int(v: Int as int) -> Int as int
                effects {Foreign} { requires -2147483648 <= v && v <= 2147483647; ensures result == v; }
            extern go trusted "example.test/bridge/probe" Signed fn echo_signed(v: Int as int64) -> Int as int64
                effects {Foreign} { requires -9223372036854775808 <= v && v <= 9223372036854775807; }
            extern go checked "example.test/bridge/probe" Unsigned fn echo_unsigned(v: FlagMask as uint64) -> Int as uint64
                effects {Foreign} { ensures result == v; }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        report = validate_go(project, source, strict=True)
        self.assertEqual(report["proofs"]["adapter.echo_signed"]["external_boundary"], "trusted")
        self.assertIn("adapter.echo_bool", report["validated"])
        executable = self.root / "abi.exe"
        compile_native(project, source, executable)
        for name, word, expected in (
            ("echo_bool", "false", False), ("echo_int", "-2147483648", -(2**31)),
            ("echo_signed", "-9223372036854775808", -(2**63)),
            ("echo_unsigned", "18446744073709551615", 2**64 - 1),
        ):
            with self.subTest(name=name):
                native = subprocess.run([str(executable), f"adapter.{name}", word],
                                        check=True, capture_output=True, timeout=10)
                self.assertEqual(json.loads(native.stdout)["result"], expected)

    @unittest.skipUnless(shutil.which("go"), "Go parser required for parallel translation validation")
    def test_translation_rejects_swapped_parallel_join_slots(self):
        self.append("replication", """
            fn lanes() -> Pair<Int, Int> effects {Schedule} {
                return parallel { return 31; } and { return 47; };
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        changed = source.replace('output[0] = integer("31")', 'output[1] = integer("31")', 1)
        changed = changed.replace('output[1] = integer("47")', 'output[0] = integer("47")', 1)
        self.assertNotEqual(source, changed)
        data = self.gets("E_GO_MISMATCH", validate_go, project, changed)
        self.assertEqual(data["function"], "replication.lanes")
        example = data["counterexample"]
        self.assertEqual(example["$amber_result"]["values"], ["31", "47"])
        self.assertEqual(example["$go_result"]["values"], ["47", "31"])
        self.assertEqual(example["$amber_trace"], example["$go_trace"])

    @unittest.skipUnless(shutil.which("go"), "Go parser required for parallel translation validation")
    def test_translation_checks_nested_parallel_schedule_and_removed_lane_effect(self):
        self.append("replication", """
            fn writes() -> Pair<Pair<Int, Int>, Int> effects {Schedule, Storage} {
                return parallel {
                    return parallel {
                        let did_store = sim.save(23, 71);
                        return 0;
                    } and { return sim.load(23); };
                } and { return sim.load(23); };
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        self.assertIn("replication.writes", validate_go(project, source)["validated"])
        changed = source.replace('v_did_store = sim_save(rt, integer("23"), integer("71"))',
                                 "v_did_store = true", 1)
        self.assertNotEqual(source, changed)
        data = self.gets("E_GO_EFFECTS", validate_go, project, changed)
        self.assertEqual(data["function"], "replication.writes")
        old_calls = [event["call"] for event in data["counterexample"]["$amber_trace"]]
        new_calls = [event["call"] for event in data["counterexample"]["$go_trace"]]
        self.assertIn("sim.save", old_calls)
        self.assertNotIn("sim.save", new_calls)
        self.assertIn("sim.schedule", new_calls)

    @unittest.skipUnless(shutil.which("go"), "Go parser required for parallel translation validation")
    def test_translation_rejects_removed_pure_schedule_step(self):
        self.append("replication", """
            fn steps() -> Pair<Int, Int> effects {Schedule} {
                return parallel {
                    let delayed = 19;
                    return 31;
                } and { return 47; };
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        changed = source.replace("var v_delayed *big.Int; ", "", 1)
        changed = changed.replace('func() { v_delayed = integer("19"); _ = v_delayed }, ', "", 1)
        self.assertNotEqual(source, changed)
        data = self.gets("E_GO_EFFECTS", validate_go, project, changed)
        self.assertEqual(data["function"], "replication.steps")
        evidence = data["counterexample"]
        self.assertEqual(len(evidence["$amber_trace"]), 3)
        self.assertEqual(len(evidence["$go_trace"]), 2)

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_rejects_reordered_effects_even_with_commutative_result(self):
        self.append("replication", """
            fn compare_reads() -> Bool effects {Clock, Random} {
                return sim.now() == sim.roll();
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        self.assertIn("replication.compare_reads", validate_go(project, source)["validated"])
        changed = source.replace("sim_now(rt).Cmp(sim_roll(rt))", "sim_roll(rt).Cmp(sim_now(rt))", 1)
        self.assertNotEqual(source, changed)
        data = self.gets("E_GO_EFFECTS", validate_go, project, changed)
        self.assertEqual(data["function"], "replication.compare_reads")
        traces = data["counterexample"]
        self.assertEqual([event["call"] for event in traces["$amber_trace"]], ["sim.now", "sim.roll"])
        self.assertEqual([event["call"] for event in traces["$go_trace"]], ["sim.roll", "sim.now"])

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_rejects_changed_or_removed_storage_calls(self):
        self.append("replication", """
            fn store(key: Int) -> Bool effects {Storage} {
                let stored = sim.save(key, 47);
                return true;
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        original = 'v_stored := sim_save(rt, v_key, integer("47"))'
        for replacement in ('v_stored := sim_save(rt, v_key, integer("48"))', "v_stored := true"):
            with self.subTest(replacement=replacement):
                changed = source.replace(original, replacement, 1)
                self.assertNotEqual(source, changed)
                data = self.gets("E_GO_EFFECTS", validate_go, project, changed)
                self.assertEqual(data["function"], "replication.store")
                evidence = data["counterexample"]
                self.assertNotEqual(evidence["$amber_trace"], evidence["$go_trace"])
                self.assertEqual(evidence["$amber_trace"][0]["arguments"][1], "47")

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_matches_actual_trace_when_conditional_arms_are_reordered(self):
        self.append("replication", """
            fn choose(flag: Bool) -> Int effects {Clock, Random} {
                return if flag { sim.now() } else { sim.roll() };
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        changed = source.replace("if v_flag { return sim_now(rt) }; return sim_roll(rt)",
                                 "if !v_flag { return sim_roll(rt) }; return sim_now(rt)", 1)
        self.assertNotEqual(source, changed)
        self.assertIn("replication.choose", validate_go(project, changed)["validated"])

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_validation_reports_enum_tag_and_payload_errors(self):
        self.append("ledger", """
            enum Mark { Marked(Int, Int), Missing }
            fn marked(first: Int, second: Int) -> Mark effects {} {
                return Mark.Marked(first, second);
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        original = 'enumValue{tag: "Marked", values: []any{v_first, v_second}}'
        for replacement in (
            'enumValue{tag: "Missing", values: []any{v_first, v_second}}',
            'enumValue{tag: "Marked", values: []any{v_second, v_first}}',
        ):
            with self.subTest(replacement=replacement):
                changed = source.replace(original, replacement, 1)
                self.assertNotEqual(source, changed)
                data = self.gets("E_GO_MISMATCH", validate_go, project, changed)
                self.assertEqual(data["function"], "ledger.marked")
                example = data["counterexample"]
                self.assertEqual(example["$amber_result"]["tag"], "Marked")
                self.assertNotEqual(example["$amber_result"], example["$go_result"])

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_validation_rejects_out_of_bounds_go_payload_read(self):
        self.append("ledger", """
            enum Mark { Marked(Int), Missing }
            fn amount(mark: Mark) -> Int effects {} {
                return match mark { Marked(inner) => inner, Missing => 0, };
            }
        """)
        project = Project(self.root)
        source = Emitter(project).source()
        changed = source.replace("v_inner := subject.values[0]", "v_inner := subject.values[1]", 1)
        self.assertNotEqual(source, changed)
        data = self.gets("E_GO_RUNTIME", validate_go, project, changed)
        self.assertEqual(data["function"], "ledger.amount")
        self.assertEqual(data["counterexample"]["mark"]["tag"], "Marked")

    @unittest.skipUnless(shutil.which("go"), "Go parser required for translation validation")
    def test_translation_runtime_safety_respects_short_circuit(self):
        self.append("ledger", "fn skipped() -> Bool effects {} { return false && true; }")
        project = Project(self.root)
        source = Emitter(project).source()
        bad_comparison = ('equalValue(enumValue{tag: "Same", values: []any{integer("1")}}, '
                          'enumValue{tag: "Same", values: []any{true}})')
        unchanged = source.replace("return (false && true)", f"return (false && {bad_comparison})", 1)
        self.assertNotEqual(source, unchanged)
        self.assertIn("ledger.skipped", validate_go(project, unchanged)["validated"])
        reached = unchanged.replace(f"false && {bad_comparison}", f"true && {bad_comparison}", 1)
        self.gets("E_GO_RUNTIME", validate_go, project, reached)

    def test_warm_cache_verifies_supported_project_without_solver(self):
        project = Project(CERTIFIED)
        cold = ProofCache(self.root / "cache")
        checked = verify(project, cache=cold)
        self.assertGreater(cold.solver_checks, 0)
        warm = ProofCache(self.root / "cache")
        with mock_patch.object(z3.Solver, "check", side_effect=AssertionError("unexpected SMT call")):
            self.assertEqual(verify(project, cache=warm), checked)
        self.assertEqual(warm.hits, 8)
        self.assertEqual(warm.solver_checks, 0)

    def test_edit_reuses_unaffected_caller_obligations(self):
        path = self.root / "certified"
        shutil.copytree(CERTIFIED, path)
        cache_dir = self.root / "cache"
        before = verify(Project(path), cache=ProofCache(cache_dir))
        file = path / "ledger.amber"
        file.write_text(file.read_text(encoding="utf-8").replace(
            "return balance - amount;", "return balance + (0 - amount);", 1,
        ), encoding="utf-8")
        next_cache = ProofCache(cache_dir)
        after = verify(Project(path), cache=next_cache)
        self.assertEqual(before["functions"]["ledger.debit_or_keep"], after["functions"]["ledger.debit_or_keep"])
        self.assertNotEqual(before["functions"]["ledger.debit"], after["functions"]["ledger.debit"])
        self.assertEqual(next_cache.statistics(),
                         {"hits": 6, "solver_checks": 2, "stored": 2, "rejected": 0, "write_errors": 0})

    def test_unavailable_cache_does_not_prevent_verification(self):
        path = self.root / "file-instead-of-cache"
        path.write_text("occupied", encoding="utf-8")
        cache = ProofCache(path)
        verify(Project(CERTIFIED), cache=cache)
        self.assertEqual(cache.solver_checks, 8)
        self.assertEqual(cache.write_errors, 8)

    def test_forged_cache_does_not_allow_bad_implementation(self):
        path = self.root / "certified"
        shutil.copytree(CERTIFIED, path)
        cache_dir = self.root / "cache"
        verify(Project(path), cache=ProofCache(cache_dir))
        file = path / "ledger.amber"
        file.write_text(file.read_text(encoding="utf-8").replace(
            "return balance - amount;", "return balance + amount;", 1,
        ), encoding="utf-8")
        invalid = Project(path)
        evidence = {}
        verify(invalid, evidence=evidence, solve=False)
        obligation = evidence["function:ledger.debit"][-1]
        attacked = ProofCache(cache_dir)
        attacked.path(obligation).write_text(json.dumps({
            "query": obligation.smt_hash, "expected": "unsat", "proof": [],
        }), encoding="utf-8")
        self.gets("E_POSTCONDITION", verify, invalid, cache=attacked)
        self.assertEqual(attacked.rejected, 1)
        self.assertGreater(attacked.solver_checks, 0)

    def test_weaker_callee_contract_is_rechecked_in_cached_caller(self):
        path = self.root / "certified"
        shutil.copytree(CERTIFIED, path)
        cache_dir = self.root / "cache"
        verify(Project(path), cache=ProofCache(cache_dir))
        file = path / "ledger.amber"
        file.write_text(file.read_text(encoding="utf-8").replace(
            "ensures result == balance - amount;", "ensures result >= 0;", 1,
        ), encoding="utf-8")
        data = self.gets("E_POSTCONDITION", verify, Project(path), cache=ProofCache(cache_dir))
        self.assertIn("ledger.debit_or_keep", data["message"])

    def test_unrelated_enum_edit_preserves_existing_smt_obligations(self):
        previous = verify(Project(self.root))
        self.append("adapter", "enum Other { First, Second }")
        current = verify(Project(self.root))
        self.assertEqual(previous["functions"]["ledger.status"]["obligations"],
                         current["functions"]["ledger.status"]["obligations"])

    def test_wrong_implementation_returns_counterexample_and_preserves_file(self):
        path = self.root / "ledger.amber"
        before = path.read_bytes()
        candidate = self.candidate("{ return balance + amount; }")
        data = self.gets("E_POSTCONDITION", patch, self.root, self.baseline, candidate, write=True)
        example = {name: int(value) for name, value in data["counterexample"].items()}
        self.assertGreater(example["amount"], 0)
        self.assertGreaterEqual(example["balance"], example["amount"])
        self.assertEqual(before, path.read_bytes())

    def test_guard_rejects_weakened_contract(self):
        self.replace("ledger", "ensures result == balance - amount;", "ensures true;")
        project = Project(self.root)
        self.assertEqual(
            self.gets("E_BASELINE", guard, project, read_json(self.baseline))["changes"],
            {"contracts": ["ledger.debit"]},
        )

    def test_compare_reports_weakened_guarantee_and_stronger_precondition(self):
        self.append("ledger", """
            fn f(x: Int) -> Int effects {}
                requires x >= 0;
                ensures result == x;
            { return x; }
        """)
        before = Project(self.root)
        self.replace("ledger", "requires x >= 0;", "requires x > 0;")
        self.replace("ledger", "ensures result == x;", "ensures true;")
        result = compare(before, Project(self.root))
        self.assertFalse(result["compatible"])
        diagnostics = result["functions"]["ledger.f"]["diagnostics"]
        self.assertEqual([item["code"] for item in diagnostics],
                         ["E_STRONGER_PRECONDITION", "E_WEAKER_POSTCONDITION"])
        self.assertEqual(diagnostics[0]["counterexample"], {"arg[0]": "0"})

    def test_compare_accepts_weaker_precondition_and_stronger_postcondition(self):
        self.append("ledger", """
            fn f(x: Int) -> Int effects {}
                requires x > 0;
                ensures result >= 0;
            { return x; }
        """)
        before = Project(self.root)
        self.replace("ledger", "requires x > 0;", "requires x >= 0;")
        self.replace("ledger", "ensures result >= 0;", "ensures result == x;")
        self.assertTrue(compare(before, Project(self.root))["compatible"])

    def test_compare_treats_new_effect_as_breaking(self):
        self.replace("checkout", "-> ledger.Balance effects {} {", "-> ledger.Balance effects {Random} {")
        diagnostics = compare(Project(EXAMPLE), Project(self.root))["functions"]["checkout.remaining"]["diagnostics"]
        self.assertEqual(diagnostics, [{"code": "E_ADDED_EFFECTS", "added": ["Random"]}])

    def test_body_patch_fills_hole_and_rejects_stale_edit(self):
        self.replace("ledger", "return balance - amount;", "return ?implementation;")
        state = Project(self.root, check_bodies=False).inspect()["functions"]["ledger.debit"]
        self.assertEqual(state["diagnostic"]["expected_type"], "ledger.Balance")
        self.assertEqual(state["diagnostic"]["scope"]["amount"], "ledger.Amount")
        self.gets("E_HOLE", Project, self.root)
        candidate = self.candidate("{ let diff = balance - amount; return diff; }")
        rejected = {**candidate, "body": candidate["body"] + " fn additional()"}
        self.gets("E_PARSE", patch, self.root, self.baseline, rejected, write=True)
        self.assertFalse(patch(self.root, self.baseline, candidate)["written"])
        self.gets("E_HOLE", Project, self.root)
        self.assertTrue(patch(self.root, self.baseline, candidate, write=True)["written"])
        self.gets("E_STALE_PATCH", patch, self.root, self.baseline, candidate, write=True)

    def test_nominality(self):
        self.replace("ledger", "return balance - amount;", "return amount;")
        self.gets("E_TYPE", Project, self.root)

    def test_bad_refinement(self):
        self.replace("ledger", "return balance - amount;", "return -amount;")
        self.gets("E_REFINEMENT", verify, Project(self.root))

    def test_impossible_precondition(self):
        self.append("ledger", "fn impossible(x: Amount) -> Int effects {} requires x <= 0; { return 0; }")
        self.gets("E_VACUOUS", verify, Project(self.root))

    def test_to_call_debit_requires_proof(self):
        self.append("ledger", "fn unsafe(b: Balance, a: Amount) -> Balance effects {} { return debit(b, a); }")
        self.gets("E_PRECONDITION", verify, Project(self.root))

    def test_short_circuit_proves_guarded_call(self):
        self.append("ledger", """
            fn can_pay(b: Balance, a: Amount) -> Bool effects {} {
                return b >= a && debit(b, a) >= 0;
            }
        """)
        project = Project(self.root)
        verify(project)
        self.assertFalse(Simulation(project, 0).entry("ledger.can_pay", [5, 6])["result"])
        self.assertTrue(Simulation(project, 0).entry("ledger.can_pay", [6, 6])["result"])

    def test_missing_match_arm(self):
        self.replace("ledger", "        InsufficientFunds => balance,\n", "")
        self.assertEqual(self.gets("E_MATCH", Project, self.root)["missing"], ["InsufficientFunds"])

    def test_nested_payloads_preserve_refinements(self):
        project = Project(self.root)
        verify(project)
        simulation = Simulation(project, 7)
        payment = simulation.entry("checkout.attempt", [100, 25])["result"]
        self.assertEqual(payment, {"tag": "Paid", "values": [
            {"tag": "Issued", "values": [75, 1700000000, 98]}
        ]})
        self.assertEqual(simulation.entry("checkout.remaining", [payment])["trace"], [])
        self.assertEqual(simulation.entry("checkout.attempt", [100, 25])["result"], payment)
        invalid = {"tag": "Paid", "values": [{"tag": "Issued", "values": [-1, 0, 0]}]}
        self.gets("E_INPUT", simulation.entry, "checkout.remaining", [invalid])

    def test_payload_counterexample_is_structured(self):
        self.append("checkout", """
            fn wrong(payment: Payment) -> Bool effects {}
                ensures result == match payment {
                    Paid(receipt) => false,
                    Declined(original) => original == 5,
                };
            { return false; }
        """)
        data = self.gets("E_POSTCONDITION", verify, Project(self.root))
        self.assertEqual(data["counterexample"]["payment"], {"tag": "Declined", "values": ["5"]})

    def test_payload_pattern_requires_correct_arity(self):
        self.replace("checkout", "Declined(original) => original,", "Declined => 0,")
        self.gets("E_MATCH", Project, self.root)

    def test_recursive_enum_is_rejected(self):
        self.append("checkout", "enum Cycle { Recur(Cycle), Stop }")
        self.gets("E_RECURSIVE_TYPE", Project, self.root)

    def test_generic_template_is_checked_without_instantiation(self):
        self.append("checkout", "enum Broken<T> { Value(Result<T>) }")
        self.gets("E_TYPE_ARITY", Project, self.root)

    def test_growing_recursive_template_is_rejected(self):
        self.append("checkout", "enum Cycle<T> { More(Cycle<Option<T>>), Done }")
        self.gets("E_RECURSIVE_TYPE", Project, self.root)

    def test_generic_argument_does_not_reverse_dependency(self):
        self.append("ledger", "enum Wrapper<T> { Wrapped(Option<T>) }")
        self.append("checkout", """
            fn wrap(payment: Payment) -> ledger.Wrapper<Payment> effects {} {
                return ledger.Wrapper::<Payment>.Wrapped(Option::<Payment>.Some(payment));
            }
        """)
        project = Project(self.root)
        verify(project)
        self.assertEqual(project.enums["ledger.Wrapper<checkout.Payment>"],
                         {"Wrapped": ("Option<checkout.Payment>",)})
        self.assertNotIn(("ledger", "checkout"), project.dependencies)
        value = {"tag": "Declined", "values": [7]}
        self.assertEqual(Simulation(project, 1).entry("checkout.wrap", [value])["result"],
                         {"tag": "Wrapped", "values": [{"tag": "Some", "values": [value]}]})

    def test_instantiations_are_distinct_nominal_types(self):
        self.append("checkout", """
            fn wrong(original: ledger.Balance) -> Option<ledger.Balance> effects {} {
                return Option::<Int>.Some(original);
            }
        """)
        self.gets("E_TYPE", Project, self.root)

    def test_qualified_constructor_and_function_can_share_short_name(self):
        self.append("checkout", """
            enum ledger { debit(Int) }
            fn wrapped(value: Int) -> ledger effects {} { return checkout.ledger.debit(value); }
            fn debit_zero(balance: ledger.Balance) -> ledger.Balance effects {}
                requires balance >= 1;
            { return ledger.debit(balance, 1); }
        """)
        project = Project(self.root)
        verify(project)
        result = Simulation(project, 1).entry("checkout.wrapped", [7])["result"]
        self.assertEqual(result, {"tag": "debit", "values": [7]})

    def test_generic_refinement_checks_constructor_payload(self):
        self.append("checkout", """
            fn wrong(raw: Int) -> Result<ledger.Amount, Bool> effects {} {
                return Result::<ledger.Amount, Bool>.Ok(raw);
            }
        """)
        self.gets("E_REFINEMENT", verify, Project(self.root))

    def test_unused_generic_contract_is_proven_for_abstract_values(self):
        self.append("ledger", """
            fn wrong<T>(left: T, right: T) -> T effects {}
                ensures result == left;
            { return right; }
        """)
        self.gets("E_POSTCONDITION", verify, Project(self.root))

    def test_generic_functions_can_forward_type_parameters(self):
        self.append("ledger", """
            fn identity<T>(value: T) -> T effects {} ensures result == value; { return value; }
            fn forward<T>(value: T) -> T effects {} ensures result == value; {
                return identity::<T>(value);
            }
            fn read(flag: Bool) -> Bool effects {} ensures result == flag; {
                return forward::<Bool>(flag);
            }
        """)
        project = Project(self.root)
        verify(project)
        self.assertEqual(Simulation(project, 1).entry("ledger.read", [True])["result"], True)
        self.gets("E_INPUT", Simulation(project, 1).entry, "ledger.forward", [True])

    def test_growing_generic_call_chain_is_rejected_before_specializing(self):
        self.append("ledger", """
            fn grows<T>(value: T) -> Int effects {} {
                return other::<Option<T>>(Option::<T>.Some(value));
            }
            fn other<T>(value: T) -> Int effects {} { return grows::<T>(value); }
        """)
        self.gets("E_RECURSION", Project, self.root)

    def test_contract_comparison_ignores_implementation_specializations(self):
        self.append("ledger", """
            fn identity<T>(value: T) -> T effects {} ensures result == value; { return value; }
            fn read() -> Bool effects {} ensures result; {
                let value = identity::<Int>(1);
                return value == 1;
            }
        """)
        before = Project(self.root)
        self.replace("ledger", "let value = identity::<Int>(1);\n                return value == 1;",
                     "let value = identity::<Bool>(true);\n                return value;")
        current = Project(self.root)
        self.assertNotEqual(set(before.functions), set(current.functions))
        self.assertTrue(compare(before, current)["compatible"])

    def test_enum_payload_respects_layer_edges(self):
        self.append("adapter", "enum Response { OK }")
        self.append("ledger", "enum Broken { References(adapter.Response) }")
        self.gets("E_ARCHITECTURE", Project, self.root)

    def test_undeclared_effect_is_rejected_even_in_dead_branch(self):
        self.append("checkout", "fn pure() -> Int effects {} { return if false { sim.roll() } else { 0 }; }")
        self.gets("E_EFFECT", Project, self.root)

    def test_forbidden_layer_dependency(self):
        self.append("ledger", "fn limits() -> Int effects {} { return adapter.default_limit(); }")
        self.gets("E_ARCHITECTURE", Project, self.root)

    def test_ffi_requires_foreign_effect(self):
        self.append("adapter", """
            extern go checked "math/bits" OnesCount64 fn passive() -> Int as int effects {} {}
        """)
        self.gets("E_EFFECT", Project, self.root)

    def test_ffi_bridge_must_prove_argument_range(self):
        self.append("adapter", """
            extern go checked "math/bits" OnesCount64 fn count_any(mask: Int as uint64) -> Int as int
                effects {Foreign} {}
        """)
        data = self.gets("E_FOREIGN_RANGE", verify, Project(self.root))
        self.assertEqual(data["parameter"], "mask")
        self.assertFalse(0 <= int(data["counterexample"]["mask"]) < 2**64)

    def test_ffi_contract_has_to_allow_a_result_for_each_valid_input(self):
        self.append("adapter", """
            extern go checked "math/bits" Reverse64 fn invalid(mask: FlagMask as uint64) -> Int as uint64
                effects {Foreign} { ensures result == mask - 1; }
        """)
        data = self.gets("E_FOREIGN_CONTRACT", verify, Project(self.root))
        self.assertEqual(data["counterexample"], {"mask": "0"})

    def test_ffi_replay_checks_mode_result_and_order(self):
        project = Project(self.root)
        report = verify(project)
        dependency = report["functions"]["adapter.enabled_flags"]["external_assumptions"]["adapter.count_flags"]
        self.assertEqual(dependency["mode"], "checked")
        self.assertEqual(dependency["package"], "math/bits")
        record = {"call": "adapter.count_flags", "arguments": [3], "value": 2}
        result = Simulation(project, 1, [record]).entry("adapter.enabled_flags", [3])
        self.assertEqual(result, {"result": True, "seed": 1, "trace": [record]})
        self.gets("E_FOREIGN_REPLAY", Simulation(project, 1, [record]).entry, "adapter.enabled_flags", [4])
        self.gets("E_FOREIGN_REPLAY", Simulation(project, 1, [record, record]).entry, "adapter.enabled_flags", [3])
        self.gets("E_FOREIGN_REFINEMENT", Simulation(project, 1, [{**record, "value": 65}]).entry,
                  "adapter.enabled_flags", [3])
        self.gets("E_FOREIGN_POSTCONDITION", Simulation(project, 1, [{**record, "value": 0}]).entry,
                  "adapter.enabled_flags", [3])

    def test_ffi_trusted_boundary_is_reported_and_baseline_protected(self):
        self.replace("adapter", "extern go checked", "extern go trusted")
        project = Project(self.root)
        self.gets("E_BASELINE", guard, project, read_json(self.baseline))
        report = verify(project)
        entry = report["functions"]["adapter.enabled_flags"]["external_assumptions"]["adapter.count_flags"]
        self.assertEqual(entry["mode"], "trusted")
        record = {"call": "adapter.count_flags", "arguments": [3], "value": 0}
        result = Simulation(project, 1, [record]).entry("adapter.enabled_flags", [3])
        self.assertIs(result["result"], False)

    def test_parallel_requires_schedule_effect_even_when_unreachable(self):
        self.append("checkout", """
            fn wrong() -> Bool effects {} {
                return if false {
                    match parallel { return true; } and { return false; } {
                        Both(left, right) => left && right,
                    }
                } else { false };
            }
        """)
        self.gets("E_EFFECT", Project, self.root)

    def test_parallel_results_follow_source_order_at_all_seeds(self):
        self.append("checkout", """
            fn ordered_pair(balance: ledger.Balance) -> Pair<Bool, ledger.Balance> effects {Schedule}
                ensures result == Pair::<Bool, ledger.Balance>.Both(true, balance);
            {
                return parallel { return true; } and { return balance; };
            }
        """)
        project = Project(self.root)
        verify(project)
        outcomes = [Simulation(project, seed).entry("checkout.ordered_pair", [20]) for seed in (0, 2)]
        self.assertEqual([result["trace"][0]["value"] for result in outcomes], [0, 1])
        self.assertTrue(all(case["result"] == {"tag": "Both", "values": [True, 20]} for case in outcomes))

    def test_parallel_checks_callee_preconditions(self):
        self.append("checkout", """
            fn wrong(balance: ledger.Balance, amount: ledger.Amount)
                -> Pair<ledger.Balance, Bool> effects {Schedule}
            {
                return parallel { return ledger.debit(balance, amount); } and { return false; };
            }
        """)
        self.gets("E_PRECONDITION", verify, Project(self.root))

    def test_recorded_race_replays_and_rejects_different_seed(self):
        record = self.root / "race.json"
        cli = [sys.executable, "-m", "amber"]
        name = "concurrency.racy_receipts"
        sweep = subprocess.run([*cli, "sweep", str(self.root), name, "--seeds", "100", "--record", str(record)],
                               capture_output=True, timeout=20)
        self.assertEqual(sweep.returncode, 1, sweep.stderr)
        failure = json.loads(sweep.stdout)["first_failure"]
        self.assertEqual(failure["seed"], 2)
        self.assertEqual(failure["trace"][-1], {"call": "sim.load", "arguments": [1], "value": 1})
        args = [*cli, "--json", "run", str(self.root), name, "--replay", str(record)]
        replay = subprocess.run(args, check=True, capture_output=True, timeout=20)
        self.assertEqual(json.loads(replay.stdout), failure)
        wrong = subprocess.run([*args, "--seed", "0"], capture_output=True, timeout=20)
        self.assertEqual(json.loads(wrong.stderr)["code"], "E_REPLAY")

    def test_source_scenario_exercises_injected_failure_and_is_protected(self):
        cli = [sys.executable, "-m", "amber"]
        name = "concurrency.receipt_write_retry"
        result = subprocess.run([*cli, "simulate", str(self.root), name],
                                check=True, capture_output=True, timeout=20)
        self.assertEqual(json.loads(result.stdout), {"ok": True, "tested": 100})
        self.replace("concurrency", "invariant safe_receipts();", "invariant true;")
        change = self.gets("E_BASELINE", guard, Project(self.root), read_json(self.baseline))
        self.assertEqual(change["changes"], {"scenarios": [name]})

    def test_distributed_faults_observe_delay_partition_and_crash_recovery(self):
        project = Project(self.root)
        name = "replication.recover_replica"
        faults = scenario_faults(project.scenarios[name])
        trace = Simulation(project, 9, faults=faults).entry(name, [])["trace"]
        self.assertEqual([event["value"] for event in trace if event["call"] == "sim.receive"],
                         ["None", {"tag": "Some", "values": [88]}, "None"])
        self.assertEqual([event["value"] for event in trace if event["call"] == "sim.send"],
                         [True, False, True])
        lifecycle = [(event["call"], event["arguments"]) for event in trace
                     if event["call"] in {"sim.crash", "sim.restart"}]
        self.assertEqual(lifecycle, [("sim.crash", [2, 7]), ("sim.restart", [2, 9])])
        self.assertEqual(trace[-1], {"call": "sim.load", "arguments": [5], "value": 42})

    def test_fault_plans_validate_and_normalize_intervals(self):
        self.assertEqual(normalize_faults({"partition": [[7, 2, 1, 5]], "write": [3, 1]}),
                         {"partition": [[2, 7, 1, 5]], "write": [1, 3]})
        for invalid in (
            {"crash": [[1, 0, 2]]}, {"delay": [[1, 3], [1, 4]]},
            {"partition": [[2, 2, 1, 3]]}, {"partition": [[1, 2, 1, 3], [2, 1, 1, 3]]},
            {"write": [True]}, {"drop": []},
        ):
            with self.subTest(faults=invalid):
                self.gets("E_FAULT_PLAN", normalize_faults, invalid)
        self.replace("replication", "crash(2, 7, 9);", "crash(2, 9, 7);")
        self.gets("E_FAULT_PLAN", Project, self.root)

    def test_overlapping_crash_windows_emit_one_crash_and_restart(self):
        self.append("replication", """
            fn lifecycle() -> Bool effects {Process} {
                let first = sim.alive(2);
                let second = sim.alive(2);
                let third = sim.alive(2);
                let fourth = sim.alive(2);
                return !first && !second && !third && fourth;
            }
        """)
        project = Project(self.root)
        result = Simulation(project, 1, faults={"crash": [[2, 1, 3], [2, 2, 4]]}).entry(
            "replication.lifecycle", [],
        )
        self.assertTrue(result["result"])
        self.assertEqual([item["call"] for item in result["trace"] if item["call"] != "sim.alive"],
                         ["sim.crash", "sim.restart"])

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for native distributed simulation")
    def test_native_distributed_run_replays_and_scheduler_changes_delivery(self):
        self.append("replication", """
            fn ordering() -> Pair<Bool, Option<Int>> effects {Network, Schedule} {
                return parallel { return sim.send(1, 2, 7); } and { return sim.receive(2); };
            }
        """)
        project = Project(self.root)
        verify(project)
        executable = self.root / "replication.exe"
        compile_native(project, Emitter(project).source(), executable)
        plan = scenario_faults(project.scenarios["replication.recover_replica"])
        outputs = []
        for name, seed, faults in (
            ("replication.recover_replica", 7, plan),
            ("replication.ordering", 0, {}), ("replication.ordering", 2, {}),
        ):
            native = subprocess.run([str(executable), "-seed", str(seed), "-faults", json.dumps(faults), name],
                                    check=True, capture_output=True, timeout=10)
            output = json.loads(native.stdout)
            self.assertEqual(output, Simulation(project, seed, faults=faults).entry(name, []))
            outputs.append(output)
        self.assertTrue(outputs[0]["result"])
        self.assertEqual(outputs[1]["result"]["values"][1], {"tag": "Some", "values": [7]})
        self.assertEqual(outputs[2]["result"]["values"][1], "None")
        path = self.root / "distribution.json"
        path.write_text(json.dumps(outputs[0]), encoding="utf-8")
        replay = subprocess.run([sys.executable, "-m", "amber", "run", str(self.root),
                                 "replication.recover_replica", "--replay", str(path)],
                                check=True, capture_output=True, timeout=20)
        self.assertEqual(json.loads(replay.stdout), outputs[0])

    def test_property_generator_respects_contract_and_samples_precondition_boundary(self):
        project = Project(self.root)
        name = "ledger.debit_conserves_amount"
        inputs = list(islice(InputGenerator(project, Domain(project), name).inputs(), 64))
        self.assertEqual(len(set(map(tuple, inputs))), 64)
        self.assertTrue(all(balance >= amount and amount > 0 for balance, amount in inputs))
        self.assertTrue(any(balance == amount for balance, amount in inputs))
        self.assertTrue(any(balance == amount + 1 for balance, amount in inputs))
        repeated = list(islice(InputGenerator(project, Domain(project), name).inputs(), 64))
        self.assertEqual(repeated, inputs)

    def test_property_generator_exhausts_nested_enum_refinements(self):
        self.append("ledger", """
            type Tiny = Int where self >= 1 && self <= 2;
            enum Choice { Flag(Bool), Number(Tiny) }
            property finite(value: Option<Choice>) effects {} {
                cases 16;
                expect true;
            }
        """)
        project = Project(self.root)
        name = "ledger.finite"
        inputs = list(InputGenerator(project, Domain(project), name).inputs())
        self.assertEqual(len(inputs), 5)
        self.assertIn(["None"], inputs)
        self.assertIn([{"tag": "Some", "values": [{"tag": "Number", "values": [1]}]}], inputs)
        self.assertIn([{"tag": "Some", "values": [{"tag": "Number", "values": [2]}]}], inputs)
        for args in inputs:
            self.assertTrue(Simulation(project, 0).entry(name, args)["result"])
        cli = [sys.executable, "-m", "amber", "test", str(self.root), name]
        result = subprocess.run(cli, check=True, capture_output=True, timeout=20)
        self.assertEqual(json.loads(result.stdout), {"ok": True, "tested": 5, "domain_exhausted": True})

    def test_property_records_boundary_failure_and_replays_after_fix(self):
        self.append("ledger", """
            type Percent = Int where 0 <= self && self <= 100;
            fn limit(value: Percent) -> Int effects {} {
                return if value == 100 { 99 } else { value + 0 };
            }
            property limit_includes_upper_bound(value: Percent) effects {} {
                cases 12;
                expect limit(value) == value;
            }
        """)
        name = "ledger.limit_includes_upper_bound"
        record = self.root / "regression.json"
        cli = [sys.executable, "-m", "amber", "test", str(self.root), name]
        failure = subprocess.run([*cli, "--record", str(record)], capture_output=True, timeout=20)
        self.assertEqual(failure.returncode, 1, failure.stderr)
        self.assertEqual(json.loads(failure.stdout)["first_failure"]["arguments"], [100])
        self.assertEqual(read_json(record)["arguments"], [100])
        replay = subprocess.run([*cli, "--replay", str(record)], capture_output=True, timeout=20)
        self.assertEqual(replay.returncode, 1, replay.stderr)
        self.replace("ledger", "return if value == 100 { 99 } else { value + 0 };", "return value + 0;")
        fixed = subprocess.run([*cli, "--replay", str(record)], check=True, capture_output=True, timeout=20)
        self.assertTrue(json.loads(fixed.stdout)["replayed"]["execution"]["result"])

    def test_baseline_protects_property_expectation(self):
        self.replace("ledger", "expect debit(balance, amount) + amount == balance;", "expect true;")
        data = self.gets("E_BASELINE", guard, Project(self.root), read_json(self.baseline))
        self.assertEqual(data["changes"], {"properties": ["ledger.debit_conserves_amount"]})

    def test_spec_analysis_distinguishes_unique_partial_and_unconstrained_results(self):
        self.append("ledger", """
            fn partial() -> Int effects {} ensures result >= 0; { return 0; }
            fn unconstrained() -> Bool effects {} ensures result || !result; { return true; }
        """)
        project = Project(self.root)
        reports = analyze(project, None)
        self.assertEqual(reports["ledger.debit"], {"type_only": False, "unique_result": True})
        partial = reports["ledger.partial"]
        self.assertFalse(partial["type_only"])
        self.assertFalse(partial["unique_result"])
        results = list(map(int, partial["example"]["results"]))
        self.assertTrue(all(value >= 0 for value in results))
        self.assertNotEqual(*results)
        unbound = reports["ledger.unconstrained"]
        self.assertTrue(unbound["type_only"])
        self.assertEqual(set(unbound["example"]["results"]), {True, False})

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for native scheduling")
    def test_native_and_interpreter_reproduce_storage_faults_and_nested_schedules(self):
        self.append("concurrency", """
            fn nested() -> Pair<Pair<Int, Int>, Int> effects {Schedule, Random} {
                return parallel {
                    return parallel { return sim.roll(); } and { return sim.roll(); };
                } and {
                    return sim.roll();
                };
            }
        """)
        project = Project(self.root)
        verify(project)
        runner = self.root / "scheduler.exe"
        compile_native(project, Emitter(project).source(), runner)
        for name, seed, faults in (
            ("concurrency.racy_receipts", 0, []), ("concurrency.racy_receipts", 2, []),
            ("concurrency.safe_receipts", 7, [1]), ("concurrency.safe_receipts", 4, [2, 1]),
            ("concurrency.nested", 2, []),
        ):
            with self.subTest(name=name, seed=seed, faults=faults):
                args = [str(runner), "-seed", str(seed)]
                if faults:
                    args.extend(("-fail-writes", ",".join(map(str, faults))))
                native = subprocess.run([*args, name], check=True, capture_output=True, timeout=10)
                expected = Simulation(project, seed, fail_writes=faults).entry(name, [])
                self.assertEqual(json.loads(native.stdout), expected)
        passed = Simulation(project, 7, fail_writes=[1]).entry("concurrency.safe_receipts", [])
        self.assertIs(passed["result"], True)
        self.assertIn({"call": "sim.save", "arguments": [1, 1], "value": False}, passed["trace"])

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for validation of Go ABI")
    def test_go_build_validates_actual_foreign_signature(self):
        self.append("adapter", """
            extern go checked "math/bits" OnesCount64 fn wrong_sig(mask: FlagMask as uint64) -> Bool as bool
                effects {Foreign} {}
        """)
        project = Project(self.root)
        verify(project)
        runner = self.root / "wrong.exe"
        data = self.gets("E_GO_BUILD", compile_native, project, Emitter(project).source(), runner)
        self.assertIn("OnesCount64", data["compiler_output"])
        self.assertFalse(runner.exists())

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for native FFI execution")
    def test_native_ffi_recording_replays_and_checked_output_can_fail(self):
        self.append("adapter", """
            extern go checked "math/bits" OnesCount64 fn promises_zero(mask: FlagMask as uint64) -> Int as int
                effects {Foreign} { ensures result == 0; }
        """)
        project = Project(self.root)
        verify(project)
        runner = self.root / "ffi.exe"
        compile_native(project, Emitter(project).source(), runner)
        args = ["adapter.enabled_flags", str(2**64 - 1)]
        native = subprocess.run([str(runner), "-seed", "7", *args], check=True, capture_output=True, timeout=10)
        record = self.root / "record.json"
        record.write_bytes(native.stdout)
        cli = [sys.executable, "-m", "amber", "run", str(self.root), args[0], "--args", f"[{args[1]}]",
               "--foreign-trace", str(record)]
        replay = subprocess.run(cli, check=True, capture_output=True, timeout=10)
        self.assertEqual(json.loads(native.stdout), json.loads(replay.stdout))
        bad_run = subprocess.run([str(runner), "adapter.promises_zero", "1"], capture_output=True, timeout=10)
        self.assertNotEqual(bad_run.returncode, 0)
        self.assertIn(b"Foreign postcondition violation", bad_run.stderr)

    def test_recursion_is_rejected(self):
        self.append("ledger", "fn recur() -> Int effects {} { return recur(); }")
        self.gets("E_RECURSION", Project, self.root)

    @unittest.skipUnless(shutil.which("go"), "Go compiler required for backend comparison")
    def test_interpreter_and_native_program_agree(self):
        self.append("checkout", """
            fn ordered() -> Bool effects {Clock, Random} {
                let x = sim.now() - sim.roll();
                return x > 0 || sim.now() == 0;
            }

            fn same(first: Payment, second: Payment) -> Bool effects {} {
                return first == second;
            }
        """)
        project = Project(self.root)
        verify(project)
        gofile = self.root / "generated.go"
        runner = self.root / "generated.exe"
        gofile.write_text(Emitter(project).source(), encoding="utf-8")
        subprocess.run(["go", "build", "-o", str(runner), str(gofile)],
                       check=True, capture_output=True, timeout=60)
        for name, values in (
            ("checkout.pay", [100, 25]), ("checkout.pay", [4, 5]),
            ("ledger.debit", [2**127, 7]), ("ledger.status", [5, 5]),
            ("checkout.ordered", []), ("checkout.attempt", [100, 25]), ("checkout.attempt", [4, 5]),
            ("checkout.remaining", [{"tag": "Declined", "values": [2**127]}]),
            ("checkout.same", [{"tag": "Declined", "values": [4]}, {"tag": "Declined", "values": [4]}]),
            ("checkout.authorize", [{"tag": "Declined", "values": [15]}]),
            ("checkout.successful_receipt", [{"tag": "Ok", "values": [
                {"tag": "Issued", "values": [75, 1700000000, 98]}
            ]}]),
        ):
            with self.subTest(name=name, values=values):
                tokens = [value if isinstance(value, str) else json.dumps(value) for value in values]
                arguments = [str(runner), "-seed", "7", name, *tokens]
                result = subprocess.run(arguments, check=True, capture_output=True, timeout=10)
                self.assertEqual(json.loads(result.stdout), Simulation(project, 7).entry(name, values))
        invalid = subprocess.run([str(runner), "ledger.debit", "4", "5"], capture_output=True, timeout=10)
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn(b"precondition", invalid.stderr)
        invalid_payload = subprocess.run(
            [str(runner), "checkout.remaining", '{"tag":"Declined","values":[-1]}'],
            capture_output=True, timeout=10,
        )
        self.assertNotEqual(invalid_payload.returncode, 0)
        self.assertIn(b"ledger.Balance", invalid_payload.stderr)


if __name__ == "__main__":
    unittest.main()
