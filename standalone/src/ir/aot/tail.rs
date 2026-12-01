use super::ssa::{Block, Exit, Id, Instruction, Module, Slots};
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

pub(super) fn returned_ids(block: &Block, last: bool, returned_yield: bool) -> Option<&[Id]> {
    if last {
        match &block.exit {
            Exit::Return(value) => return Some(&value.ids),
            Exit::Yield(value) if returned_yield => return Some(&value.ids),
            _ => {}
        }
    }
    None
}

fn tail_calls(block: &Block, returned_yield: bool, calls: &mut BTreeSet<usize>) {
    for (index, instruction) in block.code.iter().enumerate() {
        let returned = returned_ids(block, index + 1 == block.code.len(), returned_yield);
        match instruction {
            Instruction::Call(results, callee, _) if returned == Some(results.as_slice()) => {
                calls.insert(*callee);
            }
            Instruction::If {
                yes, no, result, ..
            } => {
                let forwards = returned.is_some() && returned == result.as_deref();
                tail_calls(yes, forwards, calls);
                tail_calls(no, forwards, calls);
            }
            _ => {}
        }
    }
}

pub(super) fn groups(module: &Module) -> BTreeMap<usize, usize> {
    let forward = module
        .functions
        .iter()
        .map(|(&index, function)| {
            let mut calls = BTreeSet::new();
            tail_calls(&function.body, false, &mut calls);
            // The result area belongs to the original caller. Each member of
            // a group must write the same result layout to it.
            calls.retain(|callee| {
                module
                    .functions
                    .get(callee)
                    .is_some_and(|target| target.returns == function.returns)
            });
            (index, calls)
        })
        .collect::<BTreeMap<_, _>>();
    let mut reverse = forward
        .keys()
        .map(|&index| (index, Vec::new()))
        .collect::<BTreeMap<_, _>>();
    for (&caller, callees) in &forward {
        for callee in callees {
            reverse
                .get_mut(callee)
                .expect("known tail target")
                .push(caller);
        }
    }

    // Visit successors before recording the finishing order, then walk the
    // reversed graph to find groups of mutually tail-recursive functions.
    let mut seen = BTreeSet::new();
    let mut order = Vec::new();
    let mut pending = Vec::new();
    for &root in forward.keys() {
        pending.push((root, false));
        while let Some((index, visited)) = pending.pop() {
            if visited {
                order.push(index);
            } else if seen.insert(index) {
                pending.push((index, true));
                pending.extend(forward[&index].iter().map(|&callee| (callee, false)));
            }
        }
    }
    let mut groups = BTreeMap::new();
    let mut pending = Vec::new();
    for root in order.into_iter().rev() {
        pending.push(root);
        while let Some(index) = pending.pop() {
            if let Entry::Vacant(entry) = groups.entry(index) {
                entry.insert(root);
                pending.extend(&reverse[&index]);
            }
        }
    }
    groups
}

pub(super) fn argument_capacities(
    module: &Module,
    groups: &BTreeMap<usize, usize>,
) -> BTreeMap<usize, usize> {
    let mut sizes = BTreeMap::<usize, usize>::new();
    for (&symbol, &group) in groups {
        let size = sizes.entry(group).or_default();
        *size = (*size).max(module.functions[&symbol].parameters);
    }
    groups
        .iter()
        .filter_map(|(&symbol, group)| {
            let size = sizes[group];
            (size > module.functions[&symbol].parameters).then_some((symbol, size))
        })
        .collect()
}

// Imports and synthetic dispatchers have their own calling conventions.
pub(super) fn argument_words(module: &Module, callee: usize, actual: usize) -> usize {
    module
        .integer_words
        .as_ref()
        .and_then(|words| words.argument_capacities.get(&callee).copied())
        .unwrap_or(actual)
}

pub(super) struct NativeFrames {
    pub(super) slots: BTreeMap<usize, Slots>,
    capacity: BTreeMap<usize, usize>,
}

impl NativeFrames {
    pub(super) fn new(module: &Module) -> Self {
        let slots = module
            .functions
            .iter()
            .map(|(&index, function)| (index, function.slots()))
            .collect::<BTreeMap<_, _>>();
        let group = |index| {
            module
                .integer_words
                .as_ref()
                .and_then(|words| words.tail_groups.get(&index).copied())
                .unwrap_or(index)
        };
        let mut sizes = BTreeMap::<usize, usize>::new();
        for (&index, slots) in &slots {
            let size = sizes.entry(group(index)).or_default();
            *size = (*size).max(slots.count);
        }
        let capacity = slots
            .keys()
            .map(|&index| (index, sizes[&group(index)]))
            .collect();
        Self { slots, capacity }
    }

    pub(super) fn capacity(&self, index: usize) -> usize {
        self.capacity[&index]
    }
}
