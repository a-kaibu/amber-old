use super::{Answer, Builtin, Value, Width, ssa};
use crate::ir::Program;
use crate::value::Kind;
use ssa::{Block, Exit, Function, Id, Instruction};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Range {
    low: i128,
    high: i128,
}

impl Range {
    const BOOL: Self = Self { low: 0, high: 1 };
    fn exact(value: i128) -> Self {
        Self {
            low: value,
            high: value,
        }
    }

    fn checked(low: Option<i128>, high: Option<i128>, width: Width) -> Answer<Self> {
        let error = "AOT could not prove an Int expression fits the target arithmetic width";
        Ok(Self {
            low: low.filter(|value| width.supports(*value)).ok_or(error)?,
            high: high.filter(|value| width.supports(*value)).ok_or(error)?,
        })
    }

    fn join(self, other: Self) -> Self {
        Self {
            low: self.low.min(other.low),
            high: self.high.max(other.high),
        }
    }
}

type Invocation = (usize, Vec<Range>);

struct Bounds<'a> {
    program: &'a Program,
    module: &'a ssa::Module,
    width: Width,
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
    for (&index, function) in &module.functions {
        check_constants(function, &function.body, width).map_err(|error| {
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
        active: BTreeSet::new(),
        computed: BTreeMap::new(),
        fuel: 1_000_000,
    };
    bounds.call(module.entry, Vec::new(), 0)?;
    Ok(())
}

fn scalar_constant(value: &num_bigint::BigInt, width: Width) -> Answer<i128> {
    i128::try_from(value)
        .ok()
        .filter(|value| width.supports(*value))
        .ok_or_else(|| "integer constant exceeds the target arithmetic width".into())
}

fn check_constants(function: &Function, block: &Block, width: Width) -> Answer<()> {
    let check = |id: Id| {
        if let Some(Value::Int(value)) = &function.values[id].constant {
            scalar_constant(value, width)?;
        }
        Ok::<_, String>(())
    };
    for instruction in &block.code {
        match instruction {
            Instruction::Primitive(_, _, arguments) | Instruction::Call(_, _, arguments) => {
                for id in arguments {
                    check(*id)?;
                }
            }
            Instruction::If {
                condition, yes, no, ..
            } => {
                check(*condition)?;
                check_constants(function, yes, width)?;
                check_constants(function, no, width)?;
            }
        }
    }
    if let Exit::Return(value) | Exit::Yield(value) = &block.exit {
        for id in &value.ids {
            check(*id)?;
        }
    }
    Ok(())
}

impl Bounds<'_> {
    fn call(&mut self, index: usize, arguments: Vec<Range>, depth: usize) -> Answer<Vec<Range>> {
        let name = &self.program.symbols.signatures[index].name;
        let function = &self.module.functions[&index];
        let invocation = (index, arguments);
        if let Some(result) = self.computed.get(&invocation) {
            return Ok(result.clone());
        }
        // Recursive invocations are analyzed for each distinct input range.
        // On a returning path a repeated invocation has its declared range.
        if self.active.contains(&invocation) {
            return Ok(result_ranges(function, self.width));
        }
        if depth >= 128 {
            return Err(format!(
                "E_AOT_RANGE: too many distinct call contexts at {}",
                name
            ));
        }
        self.active.insert(invocation.clone());
        let mut values = invocation.1.iter().copied().map(Some).collect::<Vec<_>>();
        values.resize(function.values.len(), None);
        let mut frame = Frame {
            function,
            values,
            returned: None,
            depth,
            width: self.width,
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
            .unwrap_or_else(|| result_ranges(function, self.width));
        self.active.remove(&invocation);
        self.computed.insert(invocation, result.clone());
        Ok(result)
    }

    fn block(&mut self, block: &Block, frame: &mut Frame<'_>) -> Answer<Outcome> {
        for instruction in &block.code {
            self.fuel = self
                .fuel
                .checked_sub(1)
                .ok_or("AOT range analysis exceeded its instruction budget")?;
            match instruction {
                Instruction::Primitive(id, operation, arguments) => {
                    frame.values[*id] = Some(builtin(
                        *operation,
                        &frame.arguments(arguments)?,
                        self.width,
                    )?);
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
                    let condition = frame.value(*condition)?;
                    let mut yielded = None;
                    let mut continues = false;
                    for (possible, branch) in [(condition.high == 1, yes), (condition.low == 0, no)]
                    {
                        if !possible {
                            continue;
                        }
                        match self.block(branch, frame)? {
                            Outcome::Continue => continues = true,
                            Outcome::Yield(ranges) => join(&mut yielded, ranges),
                            Outcome::Finished => {}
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
            Exit::Unreachable => Outcome::Finished,
        })
    }
}

struct Frame<'a> {
    function: &'a Function,
    values: Vec<Option<Range>>,
    returned: Option<Vec<Range>>,
    depth: usize,
    width: Width,
}

impl Frame<'_> {
    fn value(&self, id: Id) -> Answer<Range> {
        match &self.function.values[id].constant {
            Some(Value::Bool(value)) => Ok(Range::exact(i128::from(*value))),
            Some(Value::Int(value)) => scalar_constant(value, self.width).map(Range::exact),
            Some(_) => Err("unsupported constant in SSA range analysis".into()),
            None => self.values[id].ok_or_else(|| "unbound SSA value in range analysis".into()),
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

fn result_ranges(function: &Function, width: Width) -> Vec<Range> {
    function
        .returns
        .iter()
        .map(|kind| match kind {
            Kind::Bool => Range::BOOL,
            Kind::Int => {
                let (low, high) = width.limits();
                Range { low, high }
            }
            _ => unreachable!("validated scalar AOT kind"),
        })
        .collect()
}

fn join(ranges: &mut Option<Vec<Range>>, additional: Vec<Range>) {
    if let Some(previous) = ranges {
        debug_assert_eq!(previous.len(), additional.len());
        for (previous, range) in previous.iter_mut().zip(additional) {
            *previous = previous.join(range);
        }
    } else {
        *ranges = Some(additional);
    }
}

fn builtin(op: Builtin, args: &[Range], width: Width) -> Answer<Range> {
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
            Neg => Range::checked(value.high.checked_neg(), value.low.checked_neg(), width),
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
    let [a, b] = [left.low, left.high];
    let [c, d] = [right.low, right.high];
    match op {
        Add => Range::checked(a.checked_add(c), b.checked_add(d), width),
        Sub => Range::checked(a.checked_sub(d), b.checked_sub(c), width),
        Mul => {
            let products = [
                a.checked_mul(c),
                a.checked_mul(d),
                b.checked_mul(c),
                b.checked_mul(d),
            ];
            if products.iter().any(Option::is_none) {
                return Err(
                    "AOT could not prove multiplication fits the target arithmetic width".into(),
                );
            }
            Range::checked(
                *products.iter().min().unwrap(),
                *products.iter().max().unwrap(),
                width,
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
