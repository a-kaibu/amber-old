use super::{Binding, Candidate, Scope, Sort, Value, and};
use crate::ir::Answer;
use crate::validate_go::syntax::LaneStep;
use crate::validate_go::trace::{Capability, choose};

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
    sort: &'a Sort,
    fields: &'a [Sort; 2],
}

impl<'a> Candidate<'a> {
    pub(super) fn parallel(
        &mut self,
        kind: &str,
        code: &[Vec<LaneStep<'a>>; 2],
        scope: &Scope<'a>,
        depth: usize,
    ) -> Answer<Value> {
        if !self.capabilities.contains(&Capability::Schedule) || scope.contains_key("any") {
            return Err("parallel Go expression needs the Schedule context".into());
        }
        let sort = self
            .oracle
            .types
            .get(kind)
            .ok_or("unknown parallel result type")?;
        let fields = sort
            .datatype()
            .filter(|layout| layout.kind.starts_with("Pair$<"))
            .and_then(|layout| layout.variants.get("Both"))
            .filter(|case| case.symbol == "amber_both")
            .and_then(|case| <&[Sort; 2]>::try_from(case.fields.as_slice()).ok())
            .ok_or("parallel result must be a pair")?;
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
            sort,
            fields,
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
                state.sort.clone(),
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
                    left.sort,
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
                if kind
                    .as_ref()
                    .is_some_and(|kind| !kind.accepts_go_type(&value.sort))
                    || lane.scope.contains_key(name)
                {
                    return Err("incompatible Go lane assignment".into());
                }
                lane.scope.insert(
                    name,
                    Binding::new(Value::atom(&value.term, value.sort.clone()), true),
                );
                value
            }
            LaneStep::Return(expression) => {
                let value = self.expression(expression, &lane.scope, depth)?;
                if value.sort != state.fields[use_lane] {
                    return Err("Go lane return type differs from its parallel pair field".into());
                }
                lane.result = Some(Value::atom(&value.term, value.sort.clone()));
                value
            }
        };
        lane.next += 1;
        state.safe = and(state.safe, value.safe);
        self.interleave(code, group, state, depth)
    }
}
