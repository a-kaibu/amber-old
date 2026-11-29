use super::{Builtin, Function, Op, Symbols, Value};
use num_traits::ToPrimitive;
use std::collections::HashMap;
use std::rc::Rc;

const MAX_SOURCES: usize = 8;
const MAX_ENTRIES: usize = 65_536;

// Only calls with no path to the host solver can reuse a result across visits.
pub(super) fn entries(symbols: &Symbols, functions: &[Function]) -> [Option<usize>; 2] {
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
    ["a_scan", "a_source_owner"].map(|name| {
        symbols
            .functions
            .get(name)
            .copied()
            .filter(|index| !uses_solver[*index])
    })
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(super) struct Key {
    function: usize,
    source: *const u8,
    offset: usize,
}

#[derive(Default)]
pub(super) struct Cache {
    sources: Vec<Rc<[u8]>>,
    values: HashMap<Key, Value>,
}

impl Cache {
    pub(super) fn key(&mut self, function: usize, args: &[Value]) -> Option<Key> {
        let [Value::Text(source), Value::Int(offset)] = args else {
            return None;
        };
        // A packed project starts with the policy marker and is searched
        // repeatedly. Plain compiler source is mostly consumed in order.
        if source.first() != Some(&30) {
            return None;
        }
        let offset = offset.to_usize()?;
        if offset > source.len() {
            return None;
        }
        let pointer = source.as_ptr();
        if !self.sources.iter().any(|item| item.as_ptr() == pointer) {
            if self.sources.len() >= MAX_SOURCES || self.values.len() >= MAX_ENTRIES {
                return None;
            }
            // Retain the input until its entries are dropped, keeping its address unique.
            self.sources.push(source.clone());
        }
        Some(Key {
            function,
            source: pointer,
            offset,
        })
    }

    pub(super) fn get(&self, key: Key) -> Option<Value> {
        self.values.get(&key).cloned()
    }

    pub(super) fn save(&mut self, key: Key, value: &Value) {
        if self.values.len() < MAX_ENTRIES {
            self.values.insert(key, value.clone());
        }
    }
}
