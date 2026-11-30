use super::{Builtin, Function, Op, Symbols, Value};
use num_traits::ToPrimitive;
use std::collections::HashMap;
use std::rc::Rc;

const MAX_SOURCES: usize = 8;
const MIN_ENTRIES: usize = 65_536;
const MAX_ENTRIES: usize = 262_144;

// Only calls with no path to the host solver can reuse a result across visits.
pub(super) fn entries(symbols: &Symbols, functions: &[Function]) -> Vec<usize> {
    let mut callers = vec![Vec::new(); functions.len()];
    let mut uses_solver = vec![false; functions.len()];
    let mut work = Vec::new();
    for (caller, function) in functions.iter().enumerate() {
        for op in &function.code {
            match op {
                Op::Call(callee, _) => callers[*callee].push(caller),
                Op::Builtin(Builtin::Solve, _) if !uses_solver[caller] => {
                    uses_solver[caller] = true;
                    work.push(caller);
                }
                _ => {}
            }
        }
    }
    while let Some(callee) = work.pop() {
        for caller in callers[callee].iter().copied() {
            if !uses_solver[caller] {
                uses_solver[caller] = true;
                work.push(caller);
            }
        }
    }
    [
        "a_scan",
        "a_source_owner",
        "a_source_marker_before",
        "a_next_module_marker",
        "a_find_module",
        "a_project_lookup",
    ]
    .into_iter()
    .filter_map(|name| symbols.functions.get(name).copied())
    .filter(|index| !uses_solver[*index])
    .collect()
}

#[derive(Hash, PartialEq, Eq)]
pub(super) struct Key {
    function: usize,
    source: *const u8,
    argument: Argument,
}

#[derive(Hash, PartialEq, Eq)]
enum Argument {
    Offset(usize),
    Text(Rc<[u8]>),
}

#[derive(Default)]
pub(super) struct Cache {
    primary: Option<Rc<[u8]>>,
    sources: Vec<Rc<[u8]>>,
    values: HashMap<Key, Value>,
    capacity: usize,
}

impl Cache {
    pub(super) fn bind_source(&mut self, source: &mut Rc<[u8]>) {
        if let Some(primary) = &self.primary {
            if primary.as_ref() == source.as_ref() {
                *source = Rc::clone(primary);
                return;
            }
            *self = Self::default();
        }
        self.primary = Some(Rc::clone(source));
    }

    pub(super) fn key(&mut self, function: usize, args: &[Value]) -> Option<Key> {
        let [Value::Text(source), argument] = args else {
            return None;
        };
        // A packed project starts with the policy marker and is searched
        // repeatedly. Plain compiler source is mostly consumed in order.
        if source.first() != Some(&30) {
            return None;
        }
        let argument = match argument {
            Value::Int(offset) => {
                Argument::Offset(offset.to_usize().filter(|&n| n <= source.len())?)
            }
            Value::Text(name) if name.len() <= 1024 => Argument::Text(Rc::clone(name)),
            _ => return None,
        };
        let pointer = source.as_ptr();
        if !self.sources.iter().any(|item| item.as_ptr() == pointer) {
            if self.sources.len() >= MAX_SOURCES || self.values.len() >= MAX_ENTRIES {
                return None;
            }
            // Larger packed projects need to retain more token positions.
            self.capacity = self
                .capacity
                .max((source.len() / 2).clamp(MIN_ENTRIES, MAX_ENTRIES));
            // Retain the input until its entries are dropped, keeping its address unique.
            self.sources.push(source.clone());
        }
        Some(Key {
            function,
            source: pointer,
            argument,
        })
    }

    pub(super) fn get(&self, key: &Key) -> Option<Value> {
        self.values.get(key).cloned()
    }

    pub(super) fn save(&mut self, key: Key, value: &Value) {
        if self.values.len() < self.capacity {
            self.values.insert(key, value.clone());
        }
    }
}
