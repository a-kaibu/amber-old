use super::{Bindings, Interpreter, Json, Module, Simulation, Value};
use std::collections::BTreeSet;

impl Interpreter<'_, '_> {
    pub(super) fn isolated_lanes(
        &mut self,
        lanes: [&[Json]; 2],
        scope: &Bindings,
        depth: usize,
    ) -> Option<[Value; 2]> {
        if lanes[0].len() + lanes[1].len() < 8
            || std::thread::available_parallelism().map_or(1, usize::from) < 2
        {
            return None;
        }
        let mut checked = BTreeSet::new();
        if !lanes
            .iter()
            .flat_map(|lane| lane.iter())
            .all(|item| isolated(self.module, item, &mut checked))
        {
            return None;
        }
        let (left, right) = std::thread::scope(|threads| {
            let module = self.module;
            let budget = self.fuel;
            let left = std::thread::Builder::new()
                .spawn_scoped(threads, move || {
                    evaluate(module, lanes[0], scope, depth, budget)
                })
                .ok()?;
            let right = evaluate(module, lanes[1], scope, depth, budget);
            Some((left.join().ok()??, right?))
        })?;
        // Speculative evaluation cannot affect a failed run. If it fails or
        // exceeds the combined budget, the seeded interpreter diagnoses it.
        self.fuel = self.fuel.checked_sub(left.1)?.checked_sub(right.1)?;
        Some([left.0, right.0])
    }
}

fn evaluate(
    module: &Module,
    lane: &[Json],
    scope: &Bindings,
    depth: usize,
    budget: usize,
) -> Option<(Value, usize)> {
    let mut simulation = Simulation::new(
        0,
        Default::default(),
        None,
        None,
        Default::default(),
        Default::default(),
        false,
    )
    .ok()?;
    let mut worker = Interpreter::new(module, &mut simulation);
    worker.fuel = budget;
    let mut bindings = scope.clone();
    let (last, before) = lane.split_last()?;
    for statement in before {
        if worker
            .statement(statement, &mut bindings, depth)
            .ok()?
            .is_some()
        {
            return None;
        }
    }
    let result = worker.statement(last, &mut bindings, depth).ok()??;
    Some((result, budget - worker.fuel))
}

fn isolated(module: &Module, node: &Json, checked: &mut BTreeSet<String>) -> bool {
    let Some(items) = node.as_array() else {
        return true;
    };
    match items.as_slice() {
        [head, ..]
            if matches!(
                head.as_str(),
                Some("effect" | "parallel" | "state" | "old_state")
            ) =>
        {
            return false;
        }
        [head, name, ..] if head == "call" => {
            let Some(name) = name.as_str() else {
                return false;
            };
            let Some(function) = module.functions.get(name).and_then(Option::as_ref) else {
                return false;
            };
            if checked.insert(name.into())
                && (function.foreign.is_some()
                    || !function.effects.is_empty()
                    || !isolated(module, &function.requires, checked)
                    || !function
                        .body
                        .iter()
                        .all(|item| isolated(module, item, checked)))
            {
                return false;
            }
        }
        _ => {}
    }
    items.iter().all(|item| isolated(module, item, checked))
}
