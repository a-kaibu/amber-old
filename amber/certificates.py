from .project import digest
from .proof_kernel import Unsupported, add_rows, check_sat, check_unsat
from .proof_instances import candidate_groups, instances
from .proof_models import check_model, witness
from .proof_queries import QueryFormula
from .syntax import Problem
from .verify import verify


PAIR_LIMIT = 8192
FORMAT = "amber-proof-2"


def combine_weights(left, right, left_scale, right_scale):
    result = {index: weight * left_scale for index, weight in left.items()}
    for index, weight in right.items():
        result[index] = result.get(index, 0) + weight * right_scale
    return result


def contradiction(branch):
    """Search for a nonnegative combination of rows with a negative constant bound."""
    rows = {row: {index: 1} for index, row in enumerate(branch)}
    remaining = sorted({name for coefficients, _ in branch for name, _ in coefficients})
    budget = PAIR_LIMIT
    while True:
        for row, weights in rows.items():
            if not row[0] and row[1] < 0:
                return [list(item) for item in sorted(weights.items())]
        if not remaining:
            raise Unsupported("no contradiction in the rational relaxation of an integer branch")
        variable = remaining.pop(0)
        positive, negative, neutral = [], [], {}
        for row, weights in rows.items():
            coefficient = dict(row[0]).get(variable, 0)
            if coefficient > 0:
                positive.append((row, weights, coefficient))
            elif coefficient < 0:
                negative.append((row, weights, -coefficient))
            else:
                neutral[row] = weights
        budget -= len(positive) * len(negative)
        if budget < 0:
            raise Unsupported("linear elimination exceeds the certificate search limit")
        for left, left_weights, left_coeff in positive:
            for right, right_weights, right_coeff in negative:
                row = add_rows(left, right, right_coeff, left_coeff)
                if row not in neutral:
                    neutral[row] = combine_weights(left_weights, right_weights, right_coeff, left_coeff)
        rows = neutral


def subject(project, report):
    return digest([project.baseline(), report["functions"]])


def produce_proof(query):
    try:
        formula = QueryFormula(query.assertions, abstract=query.expected == "unsat")
    except Unsupported as unsupported:
        if query.expected == "sat":
            return {"model": witness(query.assertions, query.model)}
        try:
            for group in candidate_groups(query.assertions):
                try:
                    reduced = QueryFormula(instances(query.assertions, group), abstract=True)
                    return {"instances": group, "contradictions": [contradiction(branch) for branch in reduced.branches]}
                except Unsupported:
                    continue
        except Unsupported:
            raise unsupported from None
        raise Unsupported("no finite witness cover established for the existential")
    if query.expected == "sat":
        return formula.witness(query.model)
    return [contradiction(branch) for branch in formula.branches]


def check_proof(query, proof):
    if query.expected == "sat" and type(proof) is dict and proof.keys() == {"model"}:
        return check_model(query.assertions, proof["model"])
    if query.expected == "unsat" and type(proof) is dict and proof.keys() == {"instances", "contradictions"}:
        reduced = QueryFormula(instances(query.assertions, proof["instances"]), abstract=True)
        return check_unsat(reduced.branches, proof["contradictions"])
    formula = QueryFormula(query.assertions, abstract=query.expected == "unsat")
    if query.expected == "sat":
        return check_sat(formula.branches, formula.variables, proof)
    return check_unsat(formula.branches, proof)


def prove_queries(evidence):
    answers = {}
    for name, queries in evidence.items():
        group = []
        for query in queries:
            item = {"kind": query.kind, "smt_hash": query.smt_hash, "expected": query.expected}
            try:
                proof = produce_proof(query)
            except Unsupported as error:
                item.update({"status": "unproved", "reason": str(error)})
            else:
                item.update({"status": "proven", "proof": proof})
            group.append(item)
        answers[name] = group
    return answers


def validate(binding, evidence, certificate, *, strict):
    if (type(certificate) is not dict or certificate.keys() != {"format", "subject", "queries"}
            or certificate["format"] != FORMAT or certificate["subject"] != binding
            or type(certificate["queries"]) is not dict or certificate["queries"].keys() != evidence.keys()):
        raise Problem("E_CERTIFICATE_BINDING", "Certificate is bound to different Amber declarations or obligations")
    proven = 0
    unproved = []
    for name, queries in evidence.items():
        items = certificate["queries"][name]
        if type(items) is not list or len(items) != len(queries):
            raise Problem("E_CERTIFICATE_BINDING", f"Certificate has a different number of obligations for {name}")
        for index, (item, query) in enumerate(zip(items, queries)):
            position = {"subject": name, "obligation": index}
            if (type(item) is not dict or item.get("kind") != query.kind
                    or item.get("smt_hash") != query.smt_hash or item.get("expected") != query.expected):
                raise Problem("E_CERTIFICATE_BINDING", "Certificate obligation does not match the current query", **position)
            metadata = {"kind", "smt_hash", "expected", "status"}
            if item.get("status") == "unproved" and item.keys() == metadata | {"reason"}:
                if type(item["reason"]) is not str:
                    raise Problem("E_CERTIFICATE", "Missing certificate limitation", **position)
                unproved.append({**position, "kind": query.kind, "reason": item["reason"]})
                continue
            if item.get("status") != "proven" or item.keys() != metadata | {"proof"}:
                raise Problem("E_CERTIFICATE", "Unknown certificate record", **position)
            try:
                valid = check_proof(query, item["proof"])
            except Unsupported as error:
                raise Problem("E_CERTIFICATE", str(error), **position) from error
            if not valid:
                raise Problem("E_CERTIFICATE", "Independent proof kernel rejected the certificate", **position)
            proven += 1
    if strict and unproved:
        raise Problem("E_UNCERTIFIED", f"{len(unproved)} obligations lack independent proofs",
                      certified=proven, unproved=unproved)
    return {"certified": proven, "total": proven + len(unproved), "unproved": unproved}


def certify(project, *, strict=False):
    evidence = {}
    report = verify(project, evidence=evidence)
    binding = subject(project, report)
    certificate = {"format": FORMAT, "subject": binding, "queries": prove_queries(evidence)}
    result = validate(binding, evidence, certificate, strict=strict)
    return certificate, result


def audit(project, certificate, *, strict=False):
    evidence = {}
    report = verify(project, evidence=evidence, solve=False)
    return validate(subject(project, report), evidence, certificate, strict=strict)
