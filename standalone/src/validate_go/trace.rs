use super::Sort;
use crate::ir::Answer;
use crate::proof::symbolic::{TermKey, TermKeys};
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const MAX_EVENTS: usize = 64;
const MAX_TRACE_BYTES: usize = 1_048_576;
const MAX_PROOF_DEPTH: usize = 96;
const TERM_PREFIX: &str = "amber_go_term_";
pub(super) const NONE: &str = "(as amber_none (AmberOption Int))";
pub(super) const INITIAL_STORAGE: &str = "amber_store_initial";

#[derive(Clone, Default)]
pub(super) struct Terms(Rc<RefCell<TermTable>>);

#[derive(Default)]
struct TermTable {
    symbols: BTreeMap<(String, TermKey), String>,
    keys: TermKeys,
    definitions: String,
    costs: Vec<Cost>,
}

#[derive(Clone, Copy, Default)]
struct Cost {
    bytes: usize,
    depth: usize,
}

impl TermTable {
    fn cost(&self, expression: &str) -> Cost {
        let mut cost = Cost {
            bytes: expression.len(),
            depth: 0,
        };
        let mut depth: usize = 0;
        let mut tokens = expression
            .split_inclusive(|ch: char| ch.is_ascii_whitespace() || ch == '(' || ch == ')');
        for token in &mut tokens {
            let name = token
                .trim_end_matches(|ch: char| ch.is_ascii_whitespace() || ch == '(' || ch == ')');
            if let Some(index) = name
                .strip_prefix(TERM_PREFIX)
                .and_then(|index| index.parse::<usize>().ok())
                && let Some(alias) = self.costs.get(index)
            {
                cost.depth = cost.depth.max(depth.saturating_add(alias.depth));
                cost.bytes = cost
                    .bytes
                    .saturating_add(alias.bytes.saturating_sub(name.len()));
            }
            match token.as_bytes().last() {
                Some(b'(') => {
                    depth += 1;
                    cost.depth = cost.depth.max(depth);
                }
                Some(b')') => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        cost
    }
}

impl Terms {
    pub(super) fn share(&self, sort: &str, expression: String) -> Answer<String> {
        if expression.len() < 128 {
            return Ok(expression);
        }
        let mut table = self.0.borrow_mut();
        let key = (sort.to_owned(), table.keys.key(&expression)?);
        if let Some(symbol) = table.symbols.get(&key) {
            return Ok(symbol.clone());
        }
        let name = format!("{TERM_PREFIX}{}", table.costs.len());
        let definition = format!("(define-fun {name} () {sort} {expression})\n");
        if table.definitions.len() + definition.len() > MAX_TRACE_BYTES {
            return Err("Go trace definitions exceed the formula size limit".into());
        }
        let cost = table.cost(&expression);
        table.costs.push(cost);
        table.definitions.push_str(&definition);
        table.keys.bind(name.clone(), key.1);
        table.symbols.insert(key, name.clone());
        Ok(name)
    }

    pub(super) fn append_to(&self, query: &mut String) {
        query.push_str(&self.0.borrow().definitions);
    }

    pub(super) fn identical(&self, left: &str, right: &str) -> Answer<bool> {
        if left == right {
            return Ok(true);
        }
        let mut table = self.0.borrow_mut();
        if table.costs.is_empty() {
            return Ok(false);
        }
        Ok(table.keys.key(left)? == table.keys.key(right)?)
    }

    pub(super) fn check_expansion<'a>(
        &self,
        expressions: impl IntoIterator<Item = &'a str>,
    ) -> Answer<()> {
        let table = self.0.borrow();
        if table.costs.is_empty() {
            return Ok(());
        }
        let mut bytes = 0usize;
        for expression in expressions {
            let cost = table.cost(expression);
            bytes = bytes.saturating_add(cost.bytes);
            // The proof normalizer can inline definitions. Bound the expanded
            // query as well as the shared representation.
            if cost.depth > MAX_PROOF_DEPTH || bytes > MAX_TRACE_BYTES {
                return Err("Go trace proof exceeds the expanded formula limit".into());
            }
        }
        Ok(())
    }
}

pub(super) const DECLARATIONS: &str = concat!(
    "(declare-fun amber_trace_time (Int) Int)\n",
    "(declare-fun amber_trace_roll (Int) Int)\n",
    "(declare-fun amber_trace_saved (Int) Bool)\n",
    "(declare-fun amber_trace_sent (Int) Bool)\n",
    "(declare-fun amber_trace_alive (Int) Bool)\n",
    "(declare-fun amber_trace_local_saved (Int) Bool)\n",
    "(declare-fun amber_trace_received (Int) Bool)\n",
    "(declare-fun amber_trace_received_value (Int) Int)\n",
    "(declare-fun amber_trace_local_found (Int) Bool)\n",
    "(declare-fun amber_trace_local_value (Int) Int)\n",
    "(declare-fun amber_trace_left_lane (Int) Bool)\n",
    "(declare-fun amber_trace_foreign_int (Int) Int)\n",
    "(declare-fun amber_trace_foreign_bool (Int) Bool)\n",
);

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
pub(super) enum Capability {
    Clock,
    Random,
    Storage,
    Network,
    Process,
    Schedule,
    Foreign,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    Now,
    Roll,
    Load,
    Save,
    Send,
    Receive,
    Alive,
    PutLocal,
    GetLocal,
}

impl Effect {
    pub(super) fn amber(label: &str) -> Answer<Self> {
        match label {
            "sim.now" => Ok(Self::Now),
            "sim.roll" => Ok(Self::Roll),
            "sim.load" => Ok(Self::Load),
            "sim.save" => Ok(Self::Save),
            "sim.send" => Ok(Self::Send),
            "sim.receive" => Ok(Self::Receive),
            "sim.alive" => Ok(Self::Alive),
            "sim.put_local" => Ok(Self::PutLocal),
            "sim.get_local" => Ok(Self::GetLocal),
            _ => Err(format!("unsupported Amber trace operation {label}")),
        }
    }

    pub(super) fn go(receiver: &str, method: &str) -> Answer<Self> {
        match (receiver, method) {
            ("amber_sim", "Now") => Ok(Self::Now),
            ("amber_sim", "Roll") => Ok(Self::Roll),
            ("amber_storage", "Load") => Ok(Self::Load),
            ("amber_storage", "Save") => Ok(Self::Save),
            ("amber_sim", "Send") => Ok(Self::Send),
            ("amber_sim", "Receive") => Ok(Self::Receive),
            ("amber_sim", "Alive") => Ok(Self::Alive),
            ("amber_sim", "PutLocal") => Ok(Self::PutLocal),
            ("amber_sim", "GetLocal") => Ok(Self::GetLocal),
            _ => Err(format!("unsupported Go effect {receiver}.{method}")),
        }
    }

    pub(super) fn capability(self) -> Capability {
        match self {
            Self::Now => Capability::Clock,
            Self::Roll => Capability::Random,
            Self::Load | Self::Save => Capability::Storage,
            Self::Send | Self::Receive => Capability::Network,
            Self::Alive | Self::PutLocal | Self::GetLocal => Capability::Process,
        }
    }

    pub(super) fn signature(self) -> (usize, Sort) {
        match self {
            Self::Now | Self::Roll => (0, Sort::Int),
            Self::Load => (1, Sort::Int),
            Self::Save => (2, Sort::Bool),
            Self::Alive => (1, Sort::Bool),
            Self::Send | Self::PutLocal => (3, Sort::Bool),
            Self::Receive => (1, Sort::OptionInt),
            Self::GetLocal => (2, Sort::OptionInt),
        }
    }

    fn response(self, cursor: &Cursor, args: &[String], allow_write_faults: bool) -> String {
        // Both programs read from the same abstract transcript. Once their
        // prefixes agree, a deterministic host gives the same next response.
        let position = &cursor.position;
        match self {
            Self::Now => {
                let time = format!("(amber_trace_time {position})");
                format!("(ite (< {time} 1700000000) 1700000000 {time})")
            }
            Self::Roll => format!("(mod (amber_trace_roll {position}) 100)"),
            Self::Load => format!("(select {} {})", cursor.storage, args[0]),
            Self::Save if !allow_write_faults => "true".into(),
            Self::Save => format!("(amber_trace_saved {position})"),
            Self::Send => format!("(amber_trace_sent {position})"),
            Self::Alive => format!("(amber_trace_alive {position})"),
            Self::PutLocal => format!("(amber_trace_local_saved {position})"),
            Self::Receive => format!(
                "(ite (amber_trace_received {position}) (amber_some (amber_trace_received_value {position})) {NONE})"
            ),
            Self::GetLocal => format!(
                "(ite (amber_trace_local_found {position}) (amber_some (amber_trace_local_value {position})) {NONE})"
            ),
        }
    }
}

#[derive(PartialEq, Eq)]
enum EventKind {
    Builtin(Effect),
    External(String),
    Schedule,
}

#[derive(PartialEq, Eq)]
struct Event {
    kind: EventKind,
    position: String,
    guard: String,
    arguments: Vec<String>,
}

#[derive(PartialEq, Eq)]
struct EventKey<'a> {
    kind: &'a EventKind,
    position: TermKey,
    guard: TermKey,
    arguments: Vec<TermKey>,
}

impl Event {
    fn key(&self, keys: &mut TermKeys) -> Answer<EventKey<'_>> {
        Ok(EventKey {
            kind: &self.kind,
            position: keys.key(&self.position)?,
            guard: keys.key(&self.guard)?,
            arguments: self
                .arguments
                .iter()
                .map(|value| keys.key(value))
                .collect::<Answer<_>>()?,
        })
    }

    fn same_payload(&self, other: &Self, left: &EventKey<'_>, right: &EventKey<'_>) -> String {
        if left.kind != right.kind || left.arguments.len() != right.arguments.len() {
            return "false".into();
        }
        self.arguments
            .iter()
            .zip(&other.arguments)
            .zip(left.arguments.iter().zip(&right.arguments))
            .filter(|(_, (a, b))| a != b)
            .fold("true".into(), |same, ((a, b), _)| and(&same, &equal(a, b)))
    }
}

#[derive(Clone)]
pub(super) struct Cursor {
    position: String,
    groups: String,
    guard: String,
    pub(super) storage: String,
    terms: Terms,
}

impl Cursor {
    pub(super) fn guarded(&self, condition: &str) -> Answer<Self> {
        let guard = self.terms.share("Bool", and(&self.guard, condition))?;
        Ok(Self {
            position: self.position.clone(),
            groups: self.groups.clone(),
            guard,
            storage: self.storage.clone(),
            terms: self.terms.clone(),
        })
    }

    pub(super) fn join(self, condition: &str, yes: Self, no: Self) -> Answer<Self> {
        Ok(Self {
            position: self
                .terms
                .share("Int", choose(condition, &yes.position, &no.position))?,
            groups: self
                .terms
                .share("Int", choose(condition, &yes.groups, &no.groups))?,
            guard: self.guard,
            storage: self.terms.share(
                "(Array Int Int)",
                choose(condition, &yes.storage, &no.storage),
            )?,
            terms: self.terms,
        })
    }
}

pub(super) struct Trace {
    pub(super) cursor: Cursor,
    events: Vec<Event>,
    guarantees: Vec<String>,
    bytes: usize,
    allow_write_faults: bool,
}

impl Trace {
    pub(super) fn new(allow_write_faults: bool, terms: Terms) -> Self {
        Self {
            cursor: Cursor {
                position: "0".into(),
                groups: "0".into(),
                guard: "true".into(),
                storage: INITIAL_STORAGE.into(),
                terms,
            },
            events: Vec::new(),
            guarantees: Vec::new(),
            bytes: 0,
            allow_write_faults,
        }
    }

    pub(super) fn terms(&self) -> &Terms {
        &self.cursor.terms
    }

    pub(super) fn record(&mut self, effect: Effect, arguments: Vec<String>) -> Answer<String> {
        let response = bounded(effect.response(&self.cursor, &arguments, self.allow_write_faults))?;
        if effect == Effect::Save && self.cursor.guard != "false" {
            let before = &self.cursor.storage;
            let saved = format!("(store {before} {} {})", arguments[0], arguments[1]);
            self.cursor.storage = self
                .terms()
                .share("(Array Int Int)", choose(&response, &saved, before))?;
        }
        self.push(EventKind::Builtin(effect), arguments)?;
        Ok(response)
    }

    pub(super) fn external(
        &mut self,
        name: &str,
        sort: &Sort,
        arguments: Vec<String>,
    ) -> Answer<String> {
        let stream = match sort {
            Sort::Int => "amber_trace_foreign_int",
            Sort::Bool => "amber_trace_foreign_bool",
            _ => {
                return Err("unsupported Go foreign result type".into());
            }
        };
        let response = format!("({stream} {})", self.cursor.position);
        self.push(EventKind::External(name.to_owned()), arguments)?;
        bounded(response)
    }

    pub(super) fn guarantee(&mut self, guard: &str, guarantee: &str) -> Answer<()> {
        let guarantee = implies(&and(&self.cursor.guard, guard), guarantee);
        if guarantee != "true" {
            self.bytes += guarantee.len();
            if self.bytes > MAX_TRACE_BYTES {
                return Err("Go trace guarantees exceed the formula size limit".into());
            }
            self.guarantees.push(guarantee);
        }
        Ok(())
    }

    pub(super) fn assumptions(&self) -> String {
        conjoin(&self.guarantees)
    }

    pub(super) fn begin_group(&mut self) -> Answer<String> {
        let next = self.terms().share("Int", advance(&self.cursor.groups)?)?;
        Ok(std::mem::replace(&mut self.cursor.groups, next))
    }

    pub(super) fn scheduled_step(
        &mut self,
        group: &str,
        left: Option<usize>,
        right: Option<usize>,
    ) -> Answer<String> {
        let (take_left, step, lane) = match (left, right) {
            (Some(left), Some(right)) => {
                let condition =
                    bounded(format!("(amber_trace_left_lane {})", self.cursor.position))?;
                let step = choose(&condition, &left.to_string(), &right.to_string());
                let lane = choose(&condition, "0", "1");
                (condition, step, lane)
            }
            (Some(left), None) => ("true".into(), left.to_string(), "0".into()),
            (None, Some(right)) => ("false".into(), right.to_string(), "1".into()),
            (None, None) => return Err("expected a runnable schedule lane".into()),
        };
        self.push(EventKind::Schedule, vec![group.to_owned(), step, lane])?;
        Ok(take_left)
    }

    fn push(&mut self, kind: EventKind, arguments: Vec<String>) -> Answer<()> {
        let position = &self.cursor.position;
        if self.cursor.guard == "false" {
            return Ok(());
        }
        self.bytes += position.len() + self.cursor.guard.len();
        self.bytes += arguments.iter().map(String::len).sum::<usize>();
        if self.events.len() >= MAX_EVENTS {
            return Err("Go candidate trace exceeds the event limit".into());
        }
        if self.bytes > MAX_TRACE_BYTES {
            return Err("Go candidate trace exceeds the formula size limit".into());
        }
        self.events.push(Event {
            kind,
            position: position.clone(),
            guard: self.cursor.guard.clone(),
            arguments,
        });
        self.cursor.position = self.terms().share("Int", advance(position)?)?;
        Ok(())
    }

    pub(super) fn equivalence_conditions(&self, other: &Self) -> Answer<Vec<String>> {
        let mut aligned = Vec::new();
        let mut unmatched = Vec::new();
        let mut bytes = 0;
        let mut table = self.terms().0.borrow_mut();
        let [expected, proposed] = [self, other].map(|trace| {
            trace
                .events
                .iter()
                .map(|event| event.key(&mut table.keys))
                .collect::<Answer<Vec<_>>>()
        });
        let (expected, proposed) = (expected?, proposed?);
        // Active events have unique positions. Matching in both directions
        // also detects an added or missing event on any reachable branch.
        for (left, right, keys, candidates) in [
            (self, other, &expected, &proposed),
            (other, self, &proposed, &expected),
        ] {
            for (event, key) in left.events.iter().zip(keys) {
                if candidates.contains(key) {
                    continue;
                }
                let targets = right.events.iter().zip(candidates);
                let (destination, same) = if let Some((candidate, other_key)) = targets
                    .clone()
                    .find(|(_, other)| key.position == other.position && key.guard == other.guard)
                {
                    // With the same guard and position, these are the only
                    // active events at that position whenever the guard holds.
                    (&mut aligned, event.same_payload(candidate, key, other_key))
                } else {
                    let mut any = "false".to_owned();
                    for (candidate, other_key) in
                        targets.filter(|(_, other)| other.kind == key.kind)
                    {
                        let position = if key.position == other_key.position {
                            "true".into()
                        } else {
                            equal(&event.position, &candidate.position)
                        };
                        let matching = and(&candidate.guard, &position);
                        let matching =
                            and(&matching, &event.same_payload(candidate, key, other_key));
                        any = bounded(or(&any, &matching))?;
                        if any == "true" {
                            break;
                        }
                    }
                    (&mut unmatched, any)
                };
                let condition = implies(&event.guard, &same);
                bytes += condition.len();
                if bytes > MAX_TRACE_BYTES {
                    return Err("Go trace equivalence formula exceeds the size limit".into());
                }
                if condition != "true" {
                    destination.push(condition);
                }
            }
        }
        aligned.extend(unmatched);
        Ok(aligned)
    }
}

fn conjoin(terms: &[String]) -> String {
    match terms {
        [] => "true".into(),
        [only] => only.clone(),
        _ => format!("(and {})", terms.join(" ")),
    }
}

fn bounded(term: String) -> Answer<String> {
    if term.len() > MAX_TRACE_BYTES {
        return Err("Go trace formula exceeds the size limit".into());
    }
    Ok(term)
}

pub(super) fn not(value: &str) -> String {
    match value {
        "true" => "false".into(),
        "false" => "true".into(),
        other => format!("(not {other})"),
    }
}

pub(super) fn and(left: &str, right: &str) -> String {
    match (left, right) {
        ("false", _) | (_, "false") => "false".into(),
        ("true", value) | (value, "true") => value.into(),
        _ if left == right => left.into(),
        _ => format!("(and {left} {right})"),
    }
}

fn or(left: &str, right: &str) -> String {
    match (left, right) {
        ("true", _) | (_, "true") => "true".into(),
        ("false", value) | (value, "false") => value.into(),
        _ if left == right => left.into(),
        _ => format!("(or {left} {right})"),
    }
}

pub(super) fn implies(guard: &str, condition: &str) -> String {
    match (guard, condition) {
        ("false", _) | (_, "true") => "true".into(),
        ("true", condition) => condition.into(),
        _ if guard == condition => "true".into(),
        _ => format!("(=> {guard} {condition})"),
    }
}

pub(super) fn equal(left: &str, right: &str) -> String {
    if left == right {
        return "true".into();
    }
    format!("(= {left} {right})")
}

pub(super) fn choose(condition: &str, yes: &str, no: &str) -> String {
    match condition {
        "true" => yes.into(),
        "false" => no.into(),
        _ if yes == no => yes.into(),
        _ => format!("(ite {condition} {yes} {no})"),
    }
}

fn advance(term: &str) -> Answer<String> {
    if let Ok(index) = term.parse::<u32>() {
        return Ok((index + 1).to_string());
    }
    bounded(format!("(+ {term} 1)"))
}

#[cfg(test)]
mod tests {
    use super::Terms;

    #[test]
    fn shared_trace_still_bounds_expansion() {
        let terms = Terms::default();
        let mut term = format!("(and {}true)", "true ".repeat(32));
        term = terms.share("Bool", term).unwrap();
        assert!(terms.check_expansion([term.as_str()]).is_ok());
        for _ in 0..6 {
            term = terms
                .share("Bool", format!("(and {})", vec![term; 9].join(" ")))
                .unwrap();
        }
        assert_eq!(
            terms.check_expansion([term.as_str()]).unwrap_err(),
            "Go trace proof exceeds the expanded formula limit"
        );
    }
}
