use super::{Answer, Builtin, Program, Value};
use crate::ir::Op;
use crate::value::Kind;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Range {
    low: i64,
    high: i64,
}

impl Range {
    const BOOL: Self = Self { low: 0, high: 1 };
    const INT: Self = Self {
        low: i64::MIN,
        high: i64::MAX,
    };

    fn exact(value: i64) -> Self {
        Self {
            low: value,
            high: value,
        }
    }

    fn checked(low: i128, high: i128) -> Answer<Self> {
        let error = "AOT could not prove an Int expression fits signed 64-bit arithmetic";
        Ok(Self {
            low: low.try_into().map_err(|_| error)?,
            high: high.try_into().map_err(|_| error)?,
        })
    }

    fn join(self, other: Self) -> Self {
        Self {
            low: self.low.min(other.low),
            high: self.high.max(other.high),
        }
    }
}

#[derive(Clone)]
struct State {
    locals: Vec<Option<Range>>,
    stack: Vec<Range>,
}

impl State {
    fn pop(&mut self) -> Range {
        self.stack.pop().expect("verified operand stack")
    }

    fn take(&mut self, count: usize) -> Vec<Range> {
        self.stack.split_off(self.stack.len() - count)
    }
}

type Invocation = (usize, Vec<Range>);

struct Bounds<'a> {
    program: &'a Program,
    active: BTreeSet<Invocation>,
    computed: BTreeMap<Invocation, Range>,
    fuel: usize,
}

pub(in crate::ir) fn check(
    program: &Program,
    entry: usize,
    reachable: &BTreeSet<usize>,
) -> Answer<()> {
    for index in reachable {
        for op in &program.functions[*index].code {
            if let Op::Constant(Value::Int(value)) = op {
                i64::try_from(value.as_ref()).map_err(|_| {
                    format!(
                        "E_AOT_RANGE: integer constant exceeds signed 64-bit range in {}",
                        program.symbols.signatures[*index].name
                    )
                })?;
            }
        }
    }
    let mut bounds = Bounds {
        program,
        active: BTreeSet::new(),
        computed: BTreeMap::new(),
        fuel: 1_000_000,
    };
    bounds.call(entry, Vec::new(), 0)?;
    Ok(())
}

impl Bounds<'_> {
    fn call(&mut self, index: usize, arguments: Vec<Range>, depth: usize) -> Answer<Range> {
        let signature = &self.program.symbols.signatures[index];
        let invocation = (index, arguments);
        if let Some(&result) = self.computed.get(&invocation) {
            return Ok(result);
        }
        // A repeated call enters with the same proven input ranges. On a returning
        // path its result fits the supported representation, with unknown value.
        if self.active.contains(&invocation) {
            return Ok(result_range(signature.output));
        }
        if depth >= 128 {
            return Err(format!(
                "E_AOT_RANGE: too many distinct call contexts at {}",
                signature.name
            ));
        }
        self.active.insert(invocation.clone());
        let result = self
            .function(index, &invocation.1, depth)
            .map_err(|error| format!("E_AOT_RANGE: {error} in {}", signature.name))?;
        self.active.remove(&invocation);
        self.computed.insert(invocation, result);
        Ok(result)
    }

    fn function(&mut self, index: usize, arguments: &[Range], depth: usize) -> Answer<Range> {
        let function = &self.program.functions[index];
        let mut paths = vec![None; function.code.len() + 1];
        let mut locals = arguments.iter().copied().map(Some).collect::<Vec<_>>();
        locals.resize(function.locals.len(), None);
        paths[0] = Some(State {
            locals,
            stack: Vec::new(),
        });
        let mut result: Option<Range> = None;
        for (address, op) in function.code.iter().enumerate() {
            let Some(mut state) = paths[address].take() else {
                continue;
            };
            self.fuel = self
                .fuel
                .checked_sub(1)
                .ok_or("AOT range analysis exceeded its instruction budget")?;
            match op {
                Op::Constant(Value::Bool(value)) => {
                    state.stack.push(Range::exact(i64::from(*value)))
                }
                Op::Constant(Value::Int(value)) => {
                    let value = i64::try_from(value.as_ref())
                        .map_err(|_| "Int constant exceeds signed 64-bit range")?;
                    state.stack.push(Range::exact(value));
                }
                Op::Local(slot) => state
                    .stack
                    .push(state.locals[*slot].ok_or("unbound local in AOT path")?),
                Op::Bind(slot) => state.locals[*slot] = Some(state.pop()),
                Op::Call(callee, arity) => {
                    let args = state.take(*arity);
                    state.stack.push(self.call(*callee, args, depth + 1)?);
                }
                Op::Builtin(op, arity) => {
                    let args = state.take(*arity);
                    state.stack.push(builtin(*op, &args)?);
                }
                Op::Jump(target) => {
                    propagate(&mut paths[*target], state);
                    continue;
                }
                Op::Branch { when, to, .. } => {
                    let condition = state.pop();
                    let selected = i64::from(*when);
                    if (condition.low..=condition.high).contains(&selected) {
                        propagate(&mut paths[*to], state.clone());
                    }
                    if condition.low == selected && condition.high == selected {
                        continue;
                    }
                }
                Op::Return => {
                    let value = state.pop();
                    result = Some(result.map_or(value, |previous| previous.join(value)));
                    continue;
                }
                _ => unreachable!("validated scalar AOT operation"),
            }
            propagate(&mut paths[address + 1], state);
        }
        if paths.last().is_some_and(Option::is_some) {
            return Err("AOT path reached the end of a function without returning".into());
        }
        Ok(result.unwrap_or_else(|| result_range(self.program.symbols.signatures[index].output)))
    }
}

fn result_range(kind: Kind) -> Range {
    match kind {
        Kind::Bool => Range::BOOL,
        Kind::Int => Range::INT,
        _ => unreachable!("validated scalar AOT kind"),
    }
}

fn propagate(path: &mut Option<State>, incoming: State) {
    let Some(old) = path.as_mut() else {
        *path = Some(incoming);
        return;
    };
    debug_assert_eq!(old.stack.len(), incoming.stack.len());
    for (old, incoming) in old.stack.iter_mut().zip(incoming.stack) {
        *old = old.join(incoming);
    }
    for (old, incoming) in old.locals.iter_mut().zip(incoming.locals) {
        *old = old.zip(incoming).map(|(old, incoming)| old.join(incoming));
    }
}

fn builtin(op: Builtin, args: &[Range]) -> Answer<Range> {
    use Builtin::*;
    let truth = |yes: bool, no: bool| {
        if yes {
            Range::exact(1)
        } else if no {
            Range::exact(0)
        } else {
            Range::BOOL
        }
    };
    if let [value] = args {
        return match op {
            Neg => Range::checked(-i128::from(value.high), -i128::from(value.low)),
            Not => Ok(Range {
                low: 1 - value.high,
                high: 1 - value.low,
            }),
            _ => unreachable!("validated unary AOT operation"),
        };
    }
    let [left, right] = args else {
        unreachable!("validated binary AOT operation")
    };
    let [a, b] = [i128::from(left.low), i128::from(left.high)];
    let [c, d] = [i128::from(right.low), i128::from(right.high)];
    match op {
        Add => Range::checked(a + c, b + d),
        Sub => Range::checked(a - d, b - c),
        Mul => {
            let products = [a * c, a * d, b * c, b * d];
            Range::checked(
                *products.iter().min().unwrap(),
                *products.iter().max().unwrap(),
            )
        }
        Equal | IntEqual | Different => {
            let equal = a == b && c == d && a == c;
            let disjoint = b < c || d < a;
            Ok(if matches!(op, Different) {
                truth(disjoint, equal)
            } else {
                truth(equal, disjoint)
            })
        }
        Less => Ok(truth(b < c, a >= d)),
        LessEqual => Ok(truth(b <= c, a > d)),
        Greater => Ok(truth(a > d, b <= c)),
        GreaterEqual => Ok(truth(a >= d, b < c)),
        _ => unreachable!("validated binary AOT operation"),
    }
}
