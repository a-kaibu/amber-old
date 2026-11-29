import json
from pathlib import Path

from .certificates import FORMAT, check_proof, produce_proof
from .proof_kernel import Unsupported
from .workflow import atomic_write


class ProofCache:
    """Untrusted storage for independently checkable, individual SMT obligations."""

    def __init__(self, directory):
        self.directory = Path(directory) / FORMAT
        self.hits = 0
        self.solver_checks = 0
        self.stored = 0
        self.rejected = 0
        self.write_errors = 0

    def path(self, query):
        return self.directory / f"{query.smt_hash}.json"

    def lookup(self, query):
        try:
            record = json.loads(self.path(query).read_bytes())
        except FileNotFoundError:
            return False
        except (OSError, ValueError, RecursionError):
            self.rejected += 1
            return False
        try:
            valid = (
                type(record) is dict and record.keys() == {"query", "expected", "proof"}
                and record["query"] == query.smt_hash and record["expected"] == query.expected
                and check_proof(query, record["proof"])
            )
        except Unsupported:
            valid = False
        if not valid:
            self.rejected += 1
            return False
        self.hits += 1
        return True

    def remember(self, query):
        try:
            proof = produce_proof(query)
            if not check_proof(query, proof):
                return
        except Unsupported:
            return
        record = {"query": query.smt_hash, "expected": query.expected, "proof": proof}
        try:
            self.directory.mkdir(parents=True, exist_ok=True)
            atomic_write(self.path(query), json.dumps(record, sort_keys=True).encode("utf-8"))
        except OSError:
            self.write_errors += 1
        else:
            self.stored += 1

    def statistics(self):
        return {"hits": self.hits, "solver_checks": self.solver_checks,
                "stored": self.stored, "rejected": self.rejected, "write_errors": self.write_errors}
