use super::Sort;
use crate::ir::Answer;
use serde::Deserialize;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

const MAX_EVENTS: usize = 64;
const MAX_TRACE_BYTES: usize = 1_048_576;
pub(super) const NONE: &str = "(as amber_none (AmberOption Int))";
pub(super) const INITIAL_STORAGE: &str = "amber_store_initial";

#[derive(Clone, Default)]
pub(super) struct Terms(Rc<RefCell<TermTable>>);

#[derive(Default)]
struct TermTable {
    symbols: BTreeMap<(String, String), String>,
    definitions: String,
}

impl Terms {
    pub(super) fn share(&self, sort: &str, expression: String) -> Answer<String> {
        if expression.len() < 128 {
            return Ok(expression);
        }
        let mut table = self.0.borrow_mut();
        let key = (sort.to_owned(), expression);
        if let Some(symbol) = table.symbols.get(&key) {
            return Ok(symbol.clone());
        }
        let name = format!("amber_go_term_{}", table.symbols.len());
        let definition = format!("(define-fun {name} () {sort} {})\n", key.1);
        if table.definitions.len() + definition.len() > MAX_TRACE_BYTES {
            return Err("Go trace definitions exceed the formula size limit".into());
        }
        table.definitions.push_str(&definition);
        table.symbols.insert(key, name.clone());
        Ok(name)
    }

    pub(super) fn append_to(&self, query: &mut String) {
        query.push_str(&self.0.borrow().definitions);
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

    pub(super) fn equivalent(&self, other: &Self) -> Answer<String> {
        let mut conditions = Vec::new();
        let mut bytes = 0;
        // Active events have unique positions. Matching in both directions
        // also detects an added or missing event on any reachable branch.
        for (left, right) in [(self, other), (other, self)] {
            for event in &left.events {
                if right.events.contains(event) {
                    continue;
                }
                let mut any = "false".to_owned();
                for candidate in right.events.iter().filter(|other| other.kind == event.kind) {
                    let mut matching = and(
                        &candidate.guard,
                        &equal(&event.position, &candidate.position),
                    );
                    for (a, b) in event.arguments.iter().zip(&candidate.arguments) {
                        matching = and(&matching, &equal(a, b));
                    }
                    any = bounded(or(&any, &matching))?;
                    if any == "true" {
                        break;
                    }
                }
                let condition = implies(&event.guard, &any);
                bytes += condition.len();
                if bytes > MAX_TRACE_BYTES {
                    return Err("Go trace equivalence formula exceeds the size limit".into());
                }
                if condition != "true" {
                    conditions.push(condition);
                }
            }
        }
        Ok(conjoin(&conditions))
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
