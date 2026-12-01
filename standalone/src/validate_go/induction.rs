use super::{Layout, Measure, Oracle};
use crate::ir::Answer;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

pub(super) struct Induction {
    recursive: BTreeSet<String>,
    pub(super) declarations: String,
}

#[derive(Default)]
pub(super) struct Facts {
    pub(super) functions: BTreeSet<String>,
    pub(super) contracts: BTreeSet<String>,
    contract_bytes: usize,
}

impl Facts {
    pub(super) fn assume(&mut self, contract: String) -> Answer<()> {
        if contract == "true" || self.contracts.contains(&contract) {
            return Ok(());
        }
        let bytes = self.contract_bytes.saturating_add(contract.len());
        if bytes > super::semantics::MAX_FORMULA_BYTES {
            return Err("Go induction contracts exceed the proof formula size limit".into());
        }
        self.contract_bytes = bytes;
        self.contracts.insert(contract);
        Ok(())
    }

    pub(super) fn merge(&mut self, other: Self) -> Answer<()> {
        self.functions.extend(other.functions);
        for contract in other.contracts {
            self.assume(contract)?;
        }
        Ok(())
    }
}

impl Induction {
    pub(super) fn new(oracle: &Oracle, amber: &Layout<'_>, go: &Layout<'_>) -> Self {
        let mut calls: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for layout in [amber, go] {
            for (&name, body) in &layout.bodies {
                let edges = calls.entry(name.to_owned()).or_default();
                for tokens in body.windows(2) {
                    if tokens[1] == "(" && oracle.functions.contains_key(tokens[0]) {
                        edges.insert(tokens[0].to_owned());
                    }
                }
            }
        }

        let mut recursive = BTreeSet::new();
        let mut declarations = String::new();
        for (name, function) in &oracle.functions {
            let Some(function) = function else { continue };
            if function.measure.is_none()
                || !function.effects.is_empty()
                || !reachable(&calls, name).contains(name.as_str())
            {
                continue;
            }
            recursive.insert(name.clone());
            write!(declarations, "(declare-fun {} (", symbol(name)).unwrap();
            for parameter in &function.parameters {
                write!(declarations, "{} ", parameter.sort.smt()).unwrap();
            }
            writeln!(declarations, ") {})", function.sort.smt()).unwrap();
        }
        Self {
            recursive,
            declarations,
        }
    }

    pub(super) fn contains(&self, name: &str) -> bool {
        self.recursive.contains(name)
    }

    pub(super) fn root_measure<'a>(&self, oracle: &'a Oracle, name: &str) -> Option<&'a Measure> {
        if !self.contains(name) {
            return None;
        }
        oracle.functions.get(name)?.as_ref()?.measure.as_ref()
    }
}

pub(super) fn symbol(name: &str) -> String {
    format!("amber_induction_{name}")
}

fn reachable<'a>(calls: &'a BTreeMap<String, BTreeSet<String>>, root: &str) -> BTreeSet<&'a str> {
    let mut seen = BTreeSet::new();
    let mut pending = calls
        .get(root)
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>();
    while let Some(name) = pending.pop() {
        if seen.insert(name) {
            pending.extend(calls.get(name).into_iter().flatten().map(String::as_str));
        }
    }
    seen
}
