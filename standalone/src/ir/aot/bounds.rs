use super::{Answer, Builtin, Value, Width, ssa};
use crate::ir::{CommandImport, Program};
use crate::value::Kind;
use num_bigint::{BigInt, Sign};
use num_traits::{One, Signed, Zero};
use ssa::{Block, Exit, Function, Id, Instruction};
use std::collections::{BTreeMap, BTreeSet};

mod branches;
use branches::Predicate;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Range {
    low: BigInt,
    high: BigInt,
}

impl Range {
    fn boolean() -> Self {
        Self {
            low: BigInt::zero(),
            high: BigInt::one(),
        }
    }

    fn exact(value: BigInt) -> Self {
        Self {
            low: value.clone(),
            high: value,
        }
    }

    fn bits(&self) -> u64 {
        signed_bits(&self.low).max(signed_bits(&self.high))
    }

    fn widen(&mut self, other: Self) {
        if other.low < self.low {
            self.low = other.low;
        }
        if other.high > self.high {
            self.high = other.high;
        }
    }
}

fn signed_bits(value: &BigInt) -> u64 {
    let magnitude = if value.sign() == Sign::Minus {
        (!value).bits()
    } else {
        value.bits()
    };
    magnitude + 1
}

type Invocation = (usize, Vec<Range>);

struct Bounds<'a> {
    program: &'a Program,
    module: &'a ssa::Module,
    width: u64,
    required: u64,
    active: BTreeSet<Invocation>,
    computed: BTreeMap<Invocation, Vec<Range>>,
    fuel: usize,
}

enum Outcome {
    Continue,
    Yield(Vec<Range>),
    Finished,
}

pub(in crate::ir) fn check(program: &Program, module: &ssa::Module, width: Width) -> Answer<()> {
    measure(program, module, width.bits()).map(|_| ())
}

pub(in crate::ir) fn measure(program: &Program, module: &ssa::Module, width: u64) -> Answer<u64> {
    measure_entries(program, module, width, [(module.entry, Vec::new())])
}

pub(in crate::ir) fn check_inputs<'a>(
    program: &Program,
    module: &ssa::Module,
    alternatives: impl IntoIterator<Item = (usize, &'a [(i64, i64)])>,
) -> Answer<()> {
    let inputs = alternatives.into_iter().map(|(entry, ranges)| {
        let arguments = ranges
            .iter()
            .map(|&(min, max)| Range {
                low: min.into(),
                high: max.into(),
            })
            .collect();
        (entry, arguments)
    });
    measure_entries(program, module, 64, inputs).map(|_| ())
}

fn measure_entries(
    program: &Program,
    module: &ssa::Module,
    width: u64,
    inputs: impl IntoIterator<Item = (usize, Vec<Range>)>,
) -> Answer<u64> {
    let mut required = 2;
    for (&index, function) in &module.functions {
        check_constants(function, &function.body, width, &mut required).map_err(|error| {
            format!(
                "E_AOT_RANGE: {error} in {}",
                program.symbols.signatures[index].name
            )
        })?;
    }
    let mut bounds = Bounds {
        program,
        module,
        width,
        required,
        active: BTreeSet::new(),
        computed: BTreeMap::new(),
        fuel: 1_000_000,
    };
    for (entry, arguments) in inputs {
        bounds.call(entry, arguments, 0)?;
    }
    Ok(bounds.required)
}

fn check_constants(
    function: &Function,
    block: &Block,
    width: u64,
    required: &mut u64,
) -> Answer<()> {
    let check = |id: Id, required: &mut u64| {
        if let Some(Value::Int(value)) = &function.values[id].constant {
            let bits = signed_bits(value);
            if bits > width {
                return Err("integer constant exceeds the target arithmetic width".into());
            }
            *required = bits.max(*required);
        }
        Ok::<_, String>(())
    };
    for instruction in &block.code {
        match instruction {
            Instruction::Primitive(_, _, arguments) | Instruction::Call(_, _, arguments) => {
                for id in arguments {
                    check(*id, required)?;
                }
            }
            Instruction::If {
                condition, yes, no, ..
            } => {
                check(*condition, required)?;
                check_constants(function, yes, width, required)?;
                check_constants(function, no, width, required)?;
            }
        }
    }
    if let Exit::Return(value) | Exit::Yield(value) = &block.exit {
        for id in &value.ids {
            check(*id, required)?;
        }
    }
    Ok(())
}

impl Bounds<'_> {
    fn call(&mut self, index: usize, arguments: Vec<Range>, depth: usize) -> Answer<Vec<Range>> {
        if let Some(import) = self.module.imports.get(&index) {
            let intervals: &[(i64, i64)] = match import {
                CommandImport::Clock => &[(1_700_000_000, i64::MAX)],
                CommandImport::Random => &[(0, 99)],
                CommandImport::Load | CommandImport::State => &[(i64::MIN, i64::MAX)],
                CommandImport::Save
                | CommandImport::Send
                | CommandImport::Alive
                | CommandImport::PutLocal => &[(0, 1)],
                CommandImport::Receive | CommandImport::GetLocal => &[(0, 1), (i64::MIN, i64::MAX)],
                CommandImport::Require => &[(1, 1)],
                CommandImport::StartGroup => &[(0, i64::MAX)],
                CommandImport::Schedule => &[(0, 1)],
                _ => return Err("E_AOT_RANGE: Foreign commands require arbitrary precision".into()),
            };
            return Ok(intervals
                .iter()
                .map(|&(low, high)| {
                    let range = Range {
                        low: low.into(),
                        high: high.into(),
                    };
                    self.required = self.required.max(range.bits());
                    range
                })
                .collect());
        }
        let name = &self.program.symbols.signatures[index].name;
        let function = &self.module.functions[&index];
        let invocation = (index, arguments);
        if let Some(result) = self.computed.get(&invocation) {
            return Ok(result.clone());
        }
        // Recursive invocations are analyzed for each distinct input range.
        // On a returning path a repeated invocation has its declared range.
        if self.active.contains(&invocation) {
            return Ok(self.unknown_result(function));
        }
        if depth >= 128 {
            return Err(format!(
                "E_AOT_RANGE: too many distinct call contexts at {}",
                name
            ));
        }
        self.active.insert(invocation.clone());
        let mut values = invocation.1.iter().cloned().map(Some).collect::<Vec<_>>();
        values.resize(function.values.len(), None);
        let mut frame = Frame {
            function,
            values,
            predicates: vec![None; function.values.len()],
            returned: None,
            depth,
        };
        let outcome = self.block(&function.body, &mut frame).map_err(|error| {
            if error.starts_with("E_AOT_RANGE:") {
                error
            } else {
                format!("E_AOT_RANGE: {error} in {name}")
            }
        })?;
        if !matches!(outcome, Outcome::Finished) {
            return Err(format!(
                "E_AOT_RANGE: SSA range analysis falls through in {}",
                name
            ));
        }
        let result = frame
            .returned
            .unwrap_or_else(|| self.unknown_result(function));
        self.active.remove(&invocation);
        self.computed.insert(invocation, result.clone());
        Ok(result)
    }

    fn unknown_result(&mut self, function: &Function) -> Vec<Range> {
        let limit = BigInt::one() << (self.width - 1);
        function
            .returns
            .iter()
            .map(|kind| match kind {
                Kind::Bool => Range::boolean(),
                Kind::Int => {
                    self.required = self.width;
                    Range {
                        low: -&limit,
                        high: &limit - 1,
                    }
                }
                _ => unreachable!("validated scalar AOT kind"),
            })
            .collect()
    }

    fn block(&mut self, block: &Block, frame: &mut Frame<'_>) -> Answer<Outcome> {
        for instruction in &block.code {
            self.fuel = self
                .fuel
                .checked_sub(1)
                .ok_or("AOT range analysis exceeded its instruction budget")?;
            match instruction {
                Instruction::Primitive(id, operation, arguments) => {
                    let operands = frame.arguments(arguments)?;
                    let range = match operation {
                        Builtin::Div | Builtin::Mod => division(*operation, &operands, self.width)?,
                        _ => builtin(*operation, &operands),
                    };
                    let bits = range.bits();
                    if bits > self.width {
                        return Err(
                            "AOT could not prove an Int expression fits the target arithmetic width"
                                .into(),
                        );
                    }
                    self.required = bits.max(self.required);
                    frame.values[*id] = Some(range);
                    frame.predicates[*id] = Predicate::from_primitive(*operation, arguments);
                }
                Instruction::Call(ids, callee, arguments) => {
                    let returned =
                        self.call(*callee, frame.arguments(arguments)?, frame.depth + 1)?;
                    frame.assign(ids, returned);
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    let possible = frame.value(*condition)?;
                    let mut yielded = None;
                    let mut continues = false;
                    for (enabled, truth, branch) in [
                        (possible.high.is_one(), true, yes),
                        (possible.low.is_zero(), false, no),
                    ] {
                        if !enabled {
                            continue;
                        }
                        for refinement in frame.branch_ranges(*condition, truth)? {
                            let previous = refinement.map(|(ids, ranges)| {
                                let [left, right] = ids;
                                let [lo, hi] = ranges;
                                let saved_left = frame.values[left].replace(lo);
                                let saved_right = frame.values[right].replace(hi);
                                [(left, saved_left), (right, saved_right)]
                            });
                            let outcome = self.block(branch, frame);
                            if let Some(previous) = previous {
                                for (id, range) in previous.into_iter().rev() {
                                    frame.values[id] = range;
                                }
                            }
                            match outcome? {
                                Outcome::Continue => continues = true,
                                Outcome::Yield(ranges) => join(&mut yielded, ranges),
                                Outcome::Finished => {}
                            }
                        }
                    }
                    if let Some(ids) = result {
                        frame.assign(ids, yielded.ok_or("missing range of an SSA branch value")?);
                    } else if !continues {
                        return Ok(Outcome::Finished);
                    }
                }
            }
        }
        Ok(match &block.exit {
            Exit::Continue => Outcome::Continue,
            Exit::Yield(value) => Outcome::Yield(frame.arguments(&value.ids)?),
            Exit::Return(value) => {
                let value = frame.arguments(&value.ids)?;
                join(&mut frame.returned, value);
                Outcome::Finished
            }
            Exit::Restart(..) => return Err("unexpected managed restart".into()),
            Exit::Unreachable => Outcome::Finished,
        })
    }
}

struct Frame<'a> {
    function: &'a Function,
    values: Vec<Option<Range>>,
    predicates: Vec<Option<Predicate>>,
    returned: Option<Vec<Range>>,
    depth: usize,
}

type RefinedBranch = Option<([Id; 2], [Range; 2])>;

impl Frame<'_> {
    fn branch_ranges(&self, mut condition: Id, mut truth: bool) -> Answer<Vec<RefinedBranch>> {
        loop {
            match self.predicates[condition] {
                Some(Predicate::Negate(source)) => {
                    condition = source;
                    truth = !truth;
                }
                Some(Predicate::Compare(operation, ids @ [left, right])) => {
                    return Ok(branches::restrict(
                        operation,
                        [self.value(left)?, self.value(right)?],
                        left == right,
                        truth,
                    )
                    .into_iter()
                    .map(|ranges| (left != right).then_some((ids, ranges)))
                    .collect());
                }
                None => return Ok(vec![None]),
            }
        }
    }

    fn value(&self, id: Id) -> Answer<Range> {
        match &self.function.values[id].constant {
            Some(Value::Bool(value)) => Ok(Range::exact(BigInt::from(u8::from(*value)))),
            Some(Value::Int(value)) => Ok(Range::exact((**value).clone())),
            Some(_) => Err("unsupported constant in SSA range analysis".into()),
            None => self.values[id]
                .clone()
                .ok_or_else(|| "unbound SSA value in range analysis".into()),
        }
    }

    fn arguments(&self, values: &[Id]) -> Answer<Vec<Range>> {
        values.iter().map(|id| self.value(*id)).collect()
    }

    fn assign(&mut self, ids: &[Id], ranges: Vec<Range>) {
        debug_assert_eq!(ids.len(), ranges.len());
        for (&id, range) in ids.iter().zip(ranges) {
            self.values[id] = Some(range);
        }
    }
}

fn join(ranges: &mut Option<Vec<Range>>, additional: Vec<Range>) {
    if let Some(previous) = ranges {
        debug_assert_eq!(previous.len(), additional.len());
        for (previous, range) in previous.iter_mut().zip(additional) {
            previous.widen(range);
        }
    } else {
        *ranges = Some(additional);
    }
}

fn builtin(op: Builtin, args: &[Range]) -> Range {
    use Builtin::*;
    let truth = |yes: bool, no: bool| {
        if yes {
            Range::exact(BigInt::one())
        } else if no {
            Range::exact(BigInt::zero())
        } else {
            Range::boolean()
        }
    };
    if let [value] = args {
        return match op {
            Neg => Range {
                low: -&value.high,
                high: -&value.low,
            },
            Not => Range {
                low: 1 - &value.high,
                high: 1 - &value.low,
            },
            _ => unreachable!("validated unary AOT operation"),
        };
    }
    let [left, right] = args else {
        unreachable!("validated binary AOT operation")
    };
    let (a, b, c, d) = (&left.low, &left.high, &right.low, &right.high);
    match op {
        Add => Range {
            low: a + c,
            high: b + d,
        },
        Sub => Range {
            low: a - d,
            high: b - c,
        },
        Mul => {
            let mut products = [a * c, a * d, b * c, b * d];
            products.sort_unstable();
            let [low, _, _, high] = products;
            Range { low, high }
        }
        Equal | IntEqual | Different => {
            let equal = a == b && c == d && a == c;
            let disjoint = b < c || d < a;
            if matches!(op, Different) {
                truth(disjoint, equal)
            } else {
                truth(equal, disjoint)
            }
        }
        Less => truth(b < c, a >= d),
        LessEqual => truth(b <= c, a > d),
        Greater => truth(a > d, b <= c),
        GreaterEqual => truth(a >= d, b < c),
        _ => unreachable!("validated binary AOT operation"),
    }
}

fn division(operation: Builtin, arguments: &[Range], width: u64) -> Answer<Range> {
    if width != 64 {
        return Err("arbitrary-precision division requires the Amber runtime".into());
    }
    let [left, right] = arguments else {
        return Err("invalid AOT division arity".into());
    };
    if right.low <= BigInt::zero() && right.high >= BigInt::zero() {
        return Err("AOT could not prove that a divisor excludes zero".into());
    }
    // The signed x86-64 divide instruction traps on this pair even when the
    // program only needs the remainder.
    let minus_one = BigInt::from(-1);
    if left.low == BigInt::from(i64::MIN) && right.low <= minus_one && right.high >= minus_one {
        return Err("AOT division could overflow the signed machine word".into());
    }
    if operation == Builtin::Mod {
        return Ok(Range {
            low: BigInt::zero(),
            high: right.low.abs().max(right.high.abs()) - 1,
        });
    }
    let quotient = |value, divisor| {
        crate::value::euclidean_division(value, divisor).map(|(quotient, _)| quotient)
    };
    let mut ends = [
        quotient(&left.low, &right.low)?,
        quotient(&left.low, &right.high)?,
        quotient(&left.high, &right.low)?,
        quotient(&left.high, &right.high)?,
    ];
    ends.sort_unstable();
    let [low, _, _, high] = ends;
    Ok(Range { low, high })
}
