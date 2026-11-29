use super::{Answer, Builtin, Value, ssa};
use crate::ir::Program;
use crate::value::Kind;
use ssa::{Block, Exit, Function, Id, Instruction};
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

type Invocation = (usize, Vec<Range>);

struct Bounds<'a> {
    program: &'a Program,
    module: &'a ssa::Module,
    active: BTreeSet<Invocation>,
    computed: BTreeMap<Invocation, Range>,
    fuel: usize,
}

enum Outcome {
    Continue,
    Yield(Range),
    Finished,
}

pub(in crate::ir) fn check(program: &Program, module: &ssa::Module) -> Answer<()> {
    for (&index, function) in &module.functions {
        check_constants(function, &function.body).map_err(|error| {
            format!(
                "E_AOT_RANGE: {error} in {}",
                program.symbols.signatures[index].name
            )
        })?;
    }
    let mut bounds = Bounds {
        program,
        module,
        active: BTreeSet::new(),
        computed: BTreeMap::new(),
        fuel: 1_000_000,
    };
    bounds.call(module.entry, Vec::new(), 0)?;
    Ok(())
}

fn check_constants(function: &Function, block: &Block) -> Answer<()> {
    let check = |id: Id| {
        if let Some(Value::Int(value)) = &function.values[id].constant {
            i64::try_from(value.as_ref())
                .map_err(|_| "integer constant exceeds signed 64-bit range")?;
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
                check_constants(function, yes)?;
                check_constants(function, no)?;
            }
        }
    }
    if let Exit::Return(id) | Exit::Yield(id) = block.exit {
        check(id)?;
    }
    Ok(())
}

impl Bounds<'_> {
    fn call(&mut self, index: usize, arguments: Vec<Range>, depth: usize) -> Answer<Range> {
        let signature = &self.program.symbols.signatures[index];
        let invocation = (index, arguments);
        if let Some(&result) = self.computed.get(&invocation) {
            return Ok(result);
        }
        // Recursive invocations are analyzed for each distinct input range.
        // On a returning path a repeated invocation has its declared range.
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
        let function = &self.module.functions[&index];
        let mut values = invocation.1.iter().copied().map(Some).collect::<Vec<_>>();
        values.resize(function.values.len(), None);
        let mut frame = Frame {
            function,
            values,
            returned: None,
            depth,
        };
        let outcome = self
            .block(&function.body, &mut frame)
            .map_err(|error| {
                if error.starts_with("E_AOT_RANGE:") {
                    error
                } else {
                    format!("E_AOT_RANGE: {error} in {}", signature.name)
                }
            })?;
        if !matches!(outcome, Outcome::Finished) {
            return Err(format!(
                "E_AOT_RANGE: SSA range analysis falls through in {}",
                signature.name
            ));
        }
        let result = frame
            .returned
            .unwrap_or_else(|| result_range(signature.output));
        self.active.remove(&invocation);
        self.computed.insert(invocation, result);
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
                    frame.values[*id] = Some(builtin(*operation, &frame.arguments(arguments)?)?);
                }
                Instruction::Call(id, callee, arguments) => {
                    frame.values[*id] =
                        Some(self.call(*callee, frame.arguments(arguments)?, frame.depth + 1)?);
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
                            Outcome::Yield(range) => join(&mut yielded, range),
                            Outcome::Finished => {}
                        }
                    }
                    if let Some(id) = result {
                        frame.values[*id] =
                            Some(yielded.ok_or("missing range of an SSA branch value")?);
                    } else if !continues {
                        return Ok(Outcome::Finished);
                    }
                }
            }
        }
        Ok(match block.exit {
            Exit::Continue => Outcome::Continue,
            Exit::Yield(id) => Outcome::Yield(frame.value(id)?),
            Exit::Return(id) => {
                let value = frame.value(id)?;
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
    returned: Option<Range>,
    depth: usize,
}

impl Frame<'_> {
    fn value(&self, id: Id) -> Answer<Range> {
        match &self.function.values[id].constant {
            Some(Value::Bool(value)) => Ok(Range::exact(i64::from(*value))),
            Some(Value::Int(value)) => i64::try_from(value.as_ref())
                .map(Range::exact)
                .map_err(|_| "integer constant exceeds signed 64-bit range".into()),
            Some(_) => Err("unsupported constant in SSA range analysis".into()),
            None => self.values[id].ok_or_else(|| "unbound SSA value in range analysis".into()),
        }
    }

    fn arguments(&self, values: &[Id]) -> Answer<Vec<Range>> {
        values.iter().map(|id| self.value(*id)).collect()
    }
}

fn result_range(kind: Kind) -> Range {
    match kind {
        Kind::Bool => Range::BOOL,
        Kind::Int => Range::INT,
        _ => unreachable!("validated scalar AOT kind"),
    }
}

fn join(range: &mut Option<Range>, additional: Range) {
    *range = Some(range.map_or(additional, |previous| previous.join(additional)));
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
