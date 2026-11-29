use super::{Binding, Candidate, Scope, Sort, Value, and};
use crate::ir::Answer;
use crate::validate_go::syntax::LaneStep;
use crate::validate_go::trace::{Capability, choose};
use std::cell::Cell;
use std::rc::Rc;

const MAX_STEPS: usize = 16;

#[derive(Clone)]
struct Lane<'a> {
    next: usize,
    scope: Scope<'a>,
    result: Option<Value>,
}

#[derive(Clone)]
struct State<'a> {
    lanes: [Lane<'a>; 2],
    safe: String,
}

impl<'a> Candidate<'a> {
    pub(super) fn parallel(
        &mut self,
        code: &[Vec<LaneStep<'a>>; 2],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        if !self.capabilities.contains(&Capability::Schedule) || scope.contains_key("any") {
            return Err("parallel Go expression needs the Schedule context".into());
        }
        if code.iter().map(Vec::len).sum::<usize>() > MAX_STEPS {
            return Err("Go parallel group exceeds the step limit".into());
        }
        for lane in code {
            let Some((LaneStep::Return(_), bindings)) = lane.split_last() else {
                return Err("Go parallel lane needs a final return".into());
            };
            if bindings.iter().any(
                |step| !matches!(step, LaneStep::Bind(name, _, _) if !scope.contains_key(name)),
            ) {
                return Err("invalid or shadowed Go parallel lane binding".into());
            }
        }
        let group = self
            .trace
            .as_mut()
            .ok_or("parallel calls need a trace")?
            .begin_group()?;
        let state = State {
            lanes: std::array::from_fn(|_| Lane {
                next: 0,
                scope: scope.clone(),
                result: None,
            }),
            safe: "true".into(),
        };
        self.interleave(code, &group, state, depth)
    }

    fn interleave(
        &mut self,
        code: &[Vec<LaneStep<'a>>; 2],
        group: &str,
        state: State<'a>,
        depth: usize,
    ) -> Answer<Value> {
        let [left, right] = &state.lanes;
        if let (Some(left), Some(right)) = (&left.result, &right.result) {
            return Value::bounded(
                format!("(amber_both {} {})", left.term, right.term),
                Sort::PairBool,
                state.safe,
            );
        }
        let choice = self
            .trace
            .as_mut()
            .expect("parallel trace")
            .scheduled_step(
                group,
                left.result.is_none().then_some(left.next),
                right.result.is_none().then_some(right.next),
            )?;
        match choice.as_str() {
            "true" => self.advance_lane(code, group, state, depth, 0),
            "false" => self.advance_lane(code, group, state, depth, 1),
            _ => {
                let before_left = state.clone();
                let (left, right) = self.branches(
                    &choice,
                    |side| side.advance_lane(code, group, before_left, depth, 0),
                    |side| side.advance_lane(code, group, state, depth, 1),
                )?;
                Value::bounded(
                    choose(&choice, &left.term, &right.term),
                    Sort::PairBool,
                    choose(&choice, &left.safe, &right.safe),
                )
            }
        }
    }

    fn advance_lane(
        &mut self,
        code: &[Vec<LaneStep<'a>>; 2],
        group: &str,
        mut state: State<'a>,
        depth: usize,
        use_lane: usize,
    ) -> Answer<Value> {
        let lane = &mut state.lanes[use_lane];
        let step = code[use_lane]
            .get(lane.next)
            .ok_or("missing Go parallel step")?;
        let value = match step {
            LaneStep::Bind(name, kind, expression) => {
                let value = self.expression(expression, &lane.scope, depth)?;
                if kind.is_some_and(|kind| kind != value.sort) || lane.scope.contains_key(name) {
                    return Err("incompatible Go lane assignment".into());
                }
                lane.scope.insert(
                    name,
                    Binding {
                        value: Value::atom(&value.term, value.sort),
                        used: Rc::new(Cell::new(true)),
                    },
                );
                value
            }
            LaneStep::Return(expression) => {
                let value = self.expression(expression, &lane.scope, depth)?;
                if value.sort != Sort::Bool {
                    return Err("checked Go parallel lanes must return Bool".into());
                }
                lane.result = Some(Value::atom(&value.term, value.sort));
                value
            }
        };
        lane.next += 1;
        state.safe = and(state.safe, value.safe);
        self.interleave(code, group, state, depth)
    }
}

pub(super) fn pair_field(value: &Value, field: usize) -> Answer<Value> {
    if value.sort != Sort::PairBool {
        return Err("Go Bool pair field access requires a Bool pair".into());
    }
    let select = if field == 0 {
        "amber_left"
    } else {
        "amber_right"
    };
    Value::bounded(
        format!("({select} {})", value.term),
        Sort::Bool,
        value.safe.clone(),
    )
}
