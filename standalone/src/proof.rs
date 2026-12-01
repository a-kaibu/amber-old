#[cfg(feature = "compiler-runtime")]
pub(crate) use execute::{LinkedCompiler, call_linked_compiler, linked_compiler};
mod cuts;
mod execute;
#[cfg(not(target_family = "wasm"))]
mod project_build;
mod query;
pub(crate) use query::text::byte_term;
mod search;
mod splits;
pub(crate) mod symbolic;

#[cfg(feature = "command-runtime")]
pub(crate) use execute::run_aot_command;
#[cfg(all(
    feature = "command-runtime",
    feature = "browser",
    target_os = "unknown"
))]
pub(crate) use execute::run_browser_command;
pub use execute::{
    Clock, EffectSources, Executable, FaultPlan, Random, Recording, Run, Storage, TestRecording,
    TestReport,
};
pub(crate) use execute::{FixedEntry, STATUS_COMMAND, VerifiedApplication, VerifiedCommand};
pub(crate) use query::text::encode as text_literal;

use crate::ir::{Answer, Program};
use num_bigint::BigInt;
use num_traits::{One, Signed, Zero};
use query::{Query, Row, Sort};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const FORMAT: &str = "amber-proof-ir-v1";
const CACHE_FORMAT: &str = "amber-proof-normalized-v1";

pub(crate) mod integer_guard;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Certificate {
    format: String,
    subject: String,
    obligations: Vec<Obligation>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Obligation {
    query_hash: String,
    evidence: Evidence,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "answer", rename_all = "lowercase", deny_unknown_fields)]
enum Evidence {
    Sat {
        witness: BTreeMap<String, String>,
    },
    Unsat {
        contradictions: Vec<Vec<(usize, String)>>,
    },
    #[serde(rename = "integer_unsat")]
    IntegerUnsat {
        contradictions: Vec<cuts::Proof>,
    },
    #[serde(rename = "split_unsat")]
    SplitUnsat {
        contradictions: Vec<splits::Case>,
    },
}

pub struct Result {
    pub certificate: Vec<u8>,
    pub proved: usize,
    pub reused: usize,
}

struct ProofCache<'a> {
    directory: Option<&'a Path>,
    pending: BTreeMap<String, Evidence>,
}

#[derive(Default)]
pub(crate) struct SessionProofs {
    checked: BTreeMap<String, Evidence>,
}

impl SessionProofs {
    pub fn solve(&mut self, input: &[u8]) -> Answer<Vec<u8>> {
        if input.len() > 16 * 1024 || !input.ends_with(b"(check-sat)\n") {
            return crate::solver::solve(input);
        }
        self.prove(input)
            .or_else(|error| crate::solver::fallback(input, error))
    }

    fn prove(&mut self, input: &[u8]) -> Answer<Vec<u8>> {
        let query = query::read(input)?;
        let key = normalized_hash(&query);
        if let Some(evidence) = self.checked.get(&key)
            && let Ok(answer) = check(&query, evidence)
        {
            return Ok(answer);
        }
        let evidence = search::prove(&query)?;
        let answer = check(&query, &evidence)?;
        let cacheable = match &evidence {
            Evidence::Sat { .. } => false,
            Evidence::Unsat { contradictions } => {
                contradictions
                    .iter()
                    .flat_map(|branch| branch.iter())
                    .map(|(_, weight)| weight.len().saturating_add(32))
                    .sum::<usize>()
                    <= 16 * 1024
            }
            Evidence::IntegerUnsat { .. } | Evidence::SplitUnsat { .. } => {
                serde_json::to_vec(&evidence).is_ok_and(|bytes| bytes.len() <= 16 * 1024)
            }
        };
        if cacheable {
            if self.checked.len() >= 512 {
                self.checked.clear();
            }
            self.checked.insert(key, evidence);
        }
        Ok(answer)
    }
}

impl<'a> ProofCache<'a> {
    fn new(directory: Option<&'a Path>) -> Self {
        Self {
            directory,
            pending: BTreeMap::new(),
        }
    }

    fn prove(&mut self, input: &[u8]) -> Answer<(Obligation, Vec<u8>, bool)> {
        let query = query::read(input)?;
        let query_hash = digest(input);
        let normalized = self.directory.map(|_| normalized_hash(&query));
        let cached = self
            .directory
            .zip(normalized.as_ref())
            .and_then(|(directory, key)| {
                [(CACHE_FORMAT, key), (FORMAT, &query_hash)]
                    .into_iter()
                    .find_map(|(format, key)| {
                        let evidence = read_cache(directory, format, key)?;
                        let answer = check(&query, &evidence).ok()?;
                        Some((evidence, answer))
                    })
            });
        if let Some((evidence, answer)) = cached {
            return Ok((
                Obligation {
                    query_hash,
                    evidence,
                },
                answer,
                true,
            ));
        }
        let evidence = search::prove(&query)?;
        let answer = check(&query, &evidence)?;
        if let Some(normalized) = normalized {
            self.pending.insert(normalized, evidence.clone());
        }
        Ok((
            Obligation {
                query_hash,
                evidence,
            },
            answer,
            false,
        ))
    }

    fn save(self) -> Answer<()> {
        if let Some(dir) = self.directory {
            fs::create_dir_all(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
            for (hash, evidence) in self.pending {
                write_cache(dir, &hash, &evidence)?;
            }
        }
        Ok(())
    }
}

pub fn certify(program: &Program, source: &[u8], cache: Option<&Path>) -> Answer<Result> {
    let mut certificate = Certificate {
        format: FORMAT.into(),
        subject: digest(source),
        obligations: Vec::new(),
    };
    let mut proved = 0;
    let mut reused = 0;
    let mut proofs = ProofCache::new(cache);
    verify_source(program, source, &mut |input| {
        if !input.ends_with(b"(check-sat)\n") {
            return solve_linear(input);
        }
        let (obligation, answer, from_cache) = proofs.prove(input)?;
        reused += usize::from(from_cache);
        proved += usize::from(!from_cache);
        certificate.obligations.push(obligation);
        Ok(answer)
    })?;
    proofs.save()?;
    let certificate = serde_json::to_vec_pretty(&certificate).map_err(|error| error.to_string())?;
    Ok(Result {
        certificate,
        proved,
        reused,
    })
}

fn read_cache(directory: &Path, format: &str, query: &str) -> Option<Evidence> {
    let bytes = fs::read(directory.join(format!("{format}-{query}.json"))).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn write_cache(dir: &Path, query: &str, evidence: &Evidence) -> Answer<()> {
    let data = serde_json::to_vec(evidence).map_err(|error| error.to_string())?;
    let target = dir.join(format!("{CACHE_FORMAT}-{query}.json"));
    crate::filesystem::atomic_write(&target, &data, None)
}

fn normalized_hash(query: &Query) -> String {
    let mut hash = Sha256::new();
    hash.update((query.variables.len() as u64).to_le_bytes());
    for (name, sort) in &query.variables {
        hash_field(&mut hash, name.as_bytes());
        hash.update([u8::from(*sort == Sort::Bool)]);
    }
    hash.update((query.branches.len() as u64).to_le_bytes());
    for branch in &query.branches {
        hash.update((branch.len() as u64).to_le_bytes());
        for row in branch {
            hash_field(&mut hash, &row.bound.to_signed_bytes_le());
            hash.update((row.coefficients.len() as u64).to_le_bytes());
            for (variable, coefficient) in &row.coefficients {
                hash_field(&mut hash, variable.as_bytes());
                hash_field(&mut hash, &coefficient.to_signed_bytes_le());
            }
        }
    }
    format!("{:x}", hash.finalize())
}

fn hash_field(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

pub fn audit(program: &Program, source: &[u8], bytes: &[u8]) -> Answer<usize> {
    let certificate: Certificate = serde_json::from_slice(bytes)
        .map_err(|error| format!("invalid proof certificate: {error}"))?;
    if certificate.format != FORMAT || certificate.subject != digest(source) {
        return Err("E_CERTIFICATE_BINDING: certificate does not match the Amber source".into());
    }
    let mut remaining = certificate.obligations.iter();
    verify_source(program, source, &mut |input| {
        if !input.ends_with(b"(check-sat)\n") {
            return solve_linear(input);
        }
        let item = remaining
            .next()
            .ok_or("E_CERTIFICATE_BINDING: missing proof obligation")?;
        if item.query_hash != digest(input)
            && !query::previous_text_encoding(input)
                .is_some_and(|previous| item.query_hash == digest(&previous))
        {
            return Err("E_CERTIFICATE_BINDING: proof obligation has changed".into());
        }
        check(&query::read(input)?, &item.evidence)
    })?;
    if remaining.next().is_some() {
        return Err("E_CERTIFICATE_BINDING: unused proof obligations".into());
    }
    Ok(certificate.obligations.len())
}

pub(crate) fn verify_source(
    program: &Program,
    source: &[u8],
    solver: &mut crate::value::Solver<'_>,
) -> Answer<()> {
    program.text_entry("a_snapshot", &[source], solver)?;
    Ok(())
}

pub fn verify(program: &Program, source: &[u8], cache: Option<&Path>) -> Answer<()> {
    #[cfg(not(target_family = "wasm"))]
    if project_build::check(program, source, cache)? {
        return Ok(());
    }
    with_cache(cache, |solver| verify_source(program, source, solver))
}

fn with_cache<T>(
    cache: Option<&Path>,
    verify: impl FnOnce(&mut crate::value::Solver<'_>) -> Answer<T>,
) -> Answer<T> {
    if cache.is_none() {
        return verify(&mut crate::solver::solve);
    }
    let mut proofs = ProofCache::new(cache);
    let result = verify(&mut |input| {
        if !input.ends_with(b"(check-sat)\n") {
            return crate::solver::solve(input);
        }
        match proofs.prove(input) {
            Ok((_, answer, _)) => Ok(answer),
            Err(error) => crate::solver::fallback(input, error),
        }
    })?;
    proofs.save()?;
    Ok(result)
}

pub fn snapshot(program: &Program, source: &[u8]) -> Answer<Vec<u8>> {
    program.text_entry("a_snapshot", &[source], &mut crate::solver::solve)
}

pub fn instantiate(formula: &str, bindings: &BTreeMap<String, String>) -> Answer<String> {
    query::parse_term(formula).map(|term| term.instantiate(bindings))
}

pub fn counterexample(message: &str) -> Option<BTreeMap<&str, serde_json::Value>> {
    use query::Expr;

    let (_, model) = message
        .split_once("\nsat\n")
        .or_else(|| message.split_once("\nsat\r\n"))?;
    let Expr::List(definitions) = query::parse_term(model.trim()).ok()? else {
        return None;
    };
    let mut values = BTreeMap::new();
    for definition in definitions.iter() {
        let Ok(("define-fun", [Expr::Atom(name), Expr::List(args), Expr::Atom(sort), value])) =
            definition.prefix()
        else {
            continue;
        };
        if !args.is_empty() {
            continue;
        }
        let value = match (*sort, value) {
            ("Bool", Expr::Atom("true")) => serde_json::Value::Bool(true),
            ("Bool", Expr::Atom("false")) => serde_json::Value::Bool(false),
            ("Int", value) => {
                let number: BigInt = match value {
                    Expr::Atom(numeral) => numeral.parse().ok()?,
                    value => {
                        let Ok(("-", [Expr::Atom(numeral)])) = value.prefix() else {
                            continue;
                        };
                        -numeral.parse::<BigInt>().ok()?
                    }
                };
                serde_json::from_str(&number.to_string()).ok()?
            }
            ("String", Expr::Atom(token)) => {
                let Some(value) = query::text::decode(token) else {
                    continue;
                };
                crate::text::to_json(&value)
            }
            _ => continue,
        };
        values.insert(*name, value);
    }
    Some(values)
}

pub(crate) fn solve_linear(input: &[u8]) -> Answer<Vec<u8>> {
    if let Some(marker) = final_form(input, b"\n(eval ") {
        let query = query::read(&input[..=marker])?;
        if !query.variables.is_empty() {
            return Err("evaluation requires a closed Amber proof term".into());
        }
        let answer = check(&query, &search::prove(&query)?)?;
        if answer != b"sat\n" {
            return Ok(answer);
        }
        let request = std::str::from_utf8(&input[marker + 1..])
            .map_err(|_| "evaluation request is not UTF-8")?;
        let request = query::parse_term(request)?;
        let ("eval", [term]) = request.prefix()? else {
            return Err("invalid evaluation request".into());
        };
        return Ok(format!("sat\n{}\n", execute::ground_term(term)?).into_bytes());
    }
    if let Some(marker) = final_form(input, b"\n(get-value ") {
        let request =
            std::str::from_utf8(&input[marker + 1..]).map_err(|_| "model request is not UTF-8")?;
        let symbols = query::requested_values(request)?;
        let query = query::read_with_values(&input[..=marker], &symbols)?;
        let evidence = search::prove(&query)?;
        check(&query, &evidence)?;
        let Evidence::Sat { witness } = evidence else {
            return Err("expected a satisfiable query for requested values".into());
        };
        let text = query.text.resolve(&witness)?;
        let mut model = Vec::with_capacity(symbols.len());
        for name in symbols {
            let value = query.model_value(name, &witness, &text)?;
            model.push(format!("({name} {value})"));
        }
        return Ok(format!("sat\n({})\n", model.join("\n ")).into_bytes());
    }
    if let Some(query) = input.strip_suffix(b"(get-model)\n") {
        let query = query::read(query)?;
        let evidence = search::prove(&query)?;
        check(&query, &evidence)?;
        if let Evidence::Sat { witness } = evidence {
            let text = query.text.resolve(&witness)?;
            let mut model = String::from("sat\n(\n");
            for (name, value) in witness {
                let declaration = if let Some(token) = text.value(&name, &value) {
                    format!("  (define-fun {name} () String {token})\n")
                } else if query.variables[&name] == Sort::Bool {
                    format!("  (define-fun {name} () Bool {})\n", value == "1")
                } else {
                    format!("  (define-fun {name} () Int {value})\n")
                };
                model.push_str(&declaration);
            }
            model.push_str(")\n");
            return Ok(model.into_bytes());
        }
        return Err("expected a satisfiable query for a model".into());
    }
    let query = query::read(input)?;
    check(&query, &search::prove(&query)?)
}

fn final_form(input: &[u8], prefix: &[u8]) -> Option<usize> {
    input
        .windows(prefix.len())
        .rposition(|window| window == prefix)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn check(query: &Query, evidence: &Evidence) -> Answer<Vec<u8>> {
    match evidence {
        Evidence::Sat { .. } if query.independent_measured_results => {
            Err("independent measured results cannot establish a concrete model".into())
        }
        Evidence::Sat { witness } if check_witness(query, witness) => {
            query.text.resolve(witness)?;
            Ok(b"sat\n".to_vec())
        }
        Evidence::Unsat { contradictions } if check_contradictions(query, contradictions) => {
            Ok(b"unsat\n".to_vec())
        }
        Evidence::IntegerUnsat { contradictions } if cuts::check(query, contradictions) => {
            Ok(b"unsat\n".to_vec())
        }
        Evidence::SplitUnsat { contradictions } if splits::check(query, contradictions) => {
            Ok(b"unsat\n".to_vec())
        }
        _ => Err("E_CERTIFICATE: independent proof checker rejected the evidence".into()),
    }
}

fn check_witness(query: &Query, proof: &BTreeMap<String, String>) -> bool {
    if proof.len() != query.variables.len() {
        return false;
    }
    let mut witness = BTreeMap::new();
    for (name, sort) in &query.variables {
        let Some(value) = proof.get(name).and_then(|value| parse_decimal(value)) else {
            return false;
        };
        if *sort == Sort::Bool && !value.is_zero() && !value.is_one() {
            return false;
        }
        witness.insert(name.clone(), value);
    }
    query.admits(&witness)
}

fn check_contradictions(query: &Query, proofs: &[Vec<(usize, String)>]) -> bool {
    if proofs.len() != query.branches.len() {
        return false;
    }
    for (branch, combination) in query.branches.iter().zip(proofs) {
        let mut total = Row::default();
        let mut previous = None;
        if combination.is_empty() || combination.len() > branch.len() {
            return false;
        }
        for (index, weight) in combination {
            let Some(row) = branch.get(*index) else {
                return false;
            };
            let Some(weight) = parse_decimal(weight).filter(BigInt::is_positive) else {
                return false;
            };
            if previous.is_some_and(|prior| prior >= *index) {
                return false;
            }
            previous = Some(*index);
            total = total.add(row, &weight);
        }
        if !total.coefficients.is_empty() || !total.bound.is_negative() {
            return false;
        }
    }
    true
}

fn parse_decimal(value: &str) -> Option<BigInt> {
    if value.len() > 100_000 {
        return None;
    }
    let value_as_int = value.parse::<BigInt>().ok()?;
    (value_as_int.to_string() == value).then_some(value_as_int)
}
