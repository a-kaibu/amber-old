use super::{Block, Definition, Exit, Function, Id, Instruction, Module, Operand};
use crate::ir::Answer;
use crate::value::{Builtin, Kind, NATIVE_LIMB_BITS, NATIVE_LIMB_MASK, Value};
use num_bigint::BigInt;
use std::ops::Range;

pub const MAX_BITS: u64 = 4_096;
const MAX_INSTRUCTIONS: usize = 200_000;

pub(in crate::ir) fn expand(module: &Module, required_bits: u64) -> Answer<Module> {
    let width = required_bits.div_ceil(u64::from(NATIVE_LIMB_BITS)) as usize;
    let mut budget = MAX_INSTRUCTIONS;
    let functions = module
        .functions
        .iter()
        .map(|(&index, function)| {
            let function = Expansion::new(function, width, &mut budget)?.lower(function)?;
            Ok((index, function))
        })
        .collect::<Answer<_>>()?;
    Ok(Module {
        entry: module.entry,
        functions,
        imports: module.imports.clone(),
        integer_words: None,
    })
}

struct Expansion<'a> {
    width: usize,
    budget: &'a mut usize,
    definitions: Vec<Definition>,
    values: Vec<Range<Id>>,
    zero: Id,
    sign: Id,
    truth: Id,
}

impl<'a> Expansion<'a> {
    fn new(function: &Function, width: usize, budget: &'a mut usize) -> Answer<Self> {
        let mut expansion = Self {
            width,
            budget,
            definitions: Vec::new(),
            values: Vec::with_capacity(function.values.len()),
            zero: 0,
            sign: 0,
            truth: 0,
        };
        expansion.spend(
            function
                .values
                .iter()
                .map(|value| if value.kind == Kind::Int { width } else { 1 })
                .sum(),
        )?;
        let mask = BigInt::from(NATIVE_LIMB_MASK);
        for definition in &function.values {
            let first = expansion.definitions.len();
            match (definition.kind, &definition.constant) {
                (Kind::Int, Some(Value::Int(value))) => {
                    let mut value = (**value).clone();
                    for _ in 0..width {
                        expansion.constant(Kind::Int, Value::integer(&value & &mask));
                        value >>= NATIVE_LIMB_BITS;
                    }
                }
                (Kind::Int, None) => {
                    for _ in 0..width {
                        expansion.allocate(Kind::Int, None);
                    }
                }
                (Kind::Bool, constant) => {
                    expansion.allocate(Kind::Bool, constant.clone());
                }
                _ => unreachable!("validated numeric SSA definition"),
            }
            expansion.values.push(first..expansion.definitions.len());
        }
        expansion.zero = expansion.constant(Kind::Int, Value::integer(0));
        expansion.sign =
            expansion.constant(Kind::Int, Value::integer(1u32 << (NATIVE_LIMB_BITS - 1)));
        expansion.truth = expansion.constant(Kind::Bool, Value::Bool(true));
        Ok(expansion)
    }

    fn lower(mut self, function: &Function) -> Answer<Function> {
        let parameters = self.values[..function.parameters]
            .iter()
            .map(Range::len)
            .sum();
        let returns = function
            .returns
            .iter()
            .flat_map(|kind| {
                std::iter::repeat_n(*kind, if *kind == Kind::Int { self.width } else { 1 })
            })
            .collect();
        let body = self.block(&function.body)?;
        Ok(Function {
            parameters,
            returns,
            values: self.definitions,
            body,
        })
    }

    fn allocate(&mut self, kind: Kind, constant: Option<Value>) -> Id {
        let id = self.definitions.len();
        self.definitions.push(Definition { kind, constant });
        id
    }

    fn constant(&mut self, kind: Kind, value: Value) -> Id {
        self.allocate(kind, Some(value))
    }

    fn ids(&self, ids: &[Id]) -> Vec<Id> {
        ids.iter().flat_map(|id| self.values[*id].clone()).collect()
    }

    fn operand(&self, operand: &Operand) -> Operand {
        Operand {
            kind: operand.kind,
            ids: self.ids(&operand.ids),
        }
    }

    fn spend(&mut self, count: usize) -> Answer<()> {
        *self.budget = self.budget.checked_sub(count).ok_or(
            "E_AOT_RANGE: expanded native integer operations exceed the instruction budget",
        )?;
        Ok(())
    }

    fn block(&mut self, block: &Block) -> Answer<Block> {
        let mut code = Vec::new();
        for instruction in &block.code {
            match instruction {
                Instruction::Primitive(output, op, args) => {
                    self.primitive(*output, *op, args, &mut code)?;
                }
                Instruction::Call(outputs, callee, args) => {
                    self.spend(1 + (outputs.len() + args.len()) * self.width)?;
                    code.push(Instruction::Call(
                        self.ids(outputs),
                        *callee,
                        self.ids(args),
                    ));
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.spend(1)?;
                    code.push(Instruction::If {
                        condition: self.values[*condition].start,
                        yes: self.block(yes)?,
                        no: self.block(no)?,
                        result: result.as_ref().map(|ids| self.ids(ids)),
                    });
                }
            }
        }
        let exit = match &block.exit {
            Exit::Continue => Exit::Continue,
            Exit::Restart(..) => return Err("unexpected managed restart".into()),
            Exit::Unreachable => Exit::Unreachable,
            Exit::Yield(value) => Exit::Yield(self.operand(value)),
            Exit::Return(value) => Exit::Return(self.operand(value)),
        };
        Ok(Block { code, exit })
    }

    fn primitive(
        &mut self,
        output: Id,
        operation: Builtin,
        args: &[Id],
        code: &mut Vec<Instruction>,
    ) -> Answer<()> {
        use Builtin::*;
        let outputs = self.values[output].clone();
        let left = self.values[args[0]].clone();
        if left.len() == 1 {
            self.spend(1)?;
            code.push(Instruction::Primitive(
                outputs.start,
                operation,
                self.ids(args),
            ));
            return Ok(());
        }
        let width = self.width;
        match operation {
            Neg => {
                self.spend(width * 4)?;
                self.add_or_subtract(
                    Sub,
                    outputs,
                    std::iter::repeat_n(self.zero, width),
                    left,
                    code,
                );
            }
            Add | Sub => {
                self.spend(width * 4)?;
                let right = self.values[args[1]].clone();
                self.add_or_subtract(operation, outputs, left, right, code);
            }
            Mul => {
                self.spend(width * (width + 1) / 2 * 5)?;
                let right = self.values[args[1]].clone();
                self.multiply(outputs, left, right, code);
            }
            Equal | IntEqual | Different => {
                self.spend(width * 2 + 1)?;
                let right = self.values[args[1]].clone();
                self.equality(operation, outputs.start, left, right, code);
            }
            Less | LessEqual | Greater | GreaterEqual => {
                self.spend(width * 4 + 4)?;
                let right = self.values[args[1]].clone();
                self.order(operation, outputs.start, left, right, code);
            }
            _ => unreachable!("validated wide integer operation"),
        }
        Ok(())
    }

    fn step<const N: usize>(
        &mut self,
        kind: Kind,
        op: Builtin,
        args: [Id; N],
        code: &mut Vec<Instruction>,
    ) -> Id {
        let id = self.allocate(kind, None);
        code.push(Instruction::Primitive(id, op, Vec::from(args)));
        id
    }

    fn add_or_subtract(
        &mut self,
        operation: Builtin,
        output: Range<Id>,
        left: impl Iterator<Item = Id>,
        right: Range<Id>,
        code: &mut Vec<Instruction>,
    ) {
        let mut carry = self.zero;
        let last = output.end - 1;
        for ((output, a), b) in output.zip(left).zip(right) {
            let pair = self.step(Kind::Int, operation, [a, b], code);
            let sum = self.step(Kind::Int, Builtin::Add, [pair, carry], code);
            code.push(Instruction::Primitive(output, Builtin::LimbLow, vec![sum]));
            if output != last {
                carry = self.step(Kind::Int, Builtin::LimbHigh, [sum], code);
            }
        }
    }

    fn multiply(
        &mut self,
        output: Range<Id>,
        left: Range<Id>,
        right: Range<Id>,
        code: &mut Vec<Instruction>,
    ) {
        use Builtin::*;
        let mut accum = vec![self.zero; self.width];
        // Two 30-bit limbs and the incoming carries fit in a signed 64-bit
        // register. Truncation is exact in the proven two's-complement width.
        for (row, a) in left.enumerate() {
            let mut carry = self.zero;
            for (column, b) in right.clone().take(self.width - row).enumerate() {
                let at = row + column;
                let product = self.step(Kind::Int, Mul, [a, b], code);
                let partial = self.step(Kind::Int, Add, [product, accum[at]], code);
                let sum = self.step(Kind::Int, Add, [partial, carry], code);
                let limb = if column == 0 {
                    // This row is the last contributor to limb `row`.
                    let id = output.start + row;
                    code.push(Instruction::Primitive(id, LimbLow, vec![sum]));
                    id
                } else {
                    self.step(Kind::Int, LimbLow, [sum], code)
                };
                accum[at] = limb;
                if at + 1 < self.width {
                    carry = self.step(Kind::Int, LimbHigh, [sum], code);
                }
            }
        }
    }

    fn equality(
        &mut self,
        operation: Builtin,
        output: Id,
        left: Range<Id>,
        right: Range<Id>,
        code: &mut Vec<Instruction>,
    ) {
        let mut equal = self.truth;
        for (a, b) in left.zip(right) {
            let same = self.step(Kind::Bool, Builtin::Equal, [a, b], code);
            equal = self.step(Kind::Bool, Builtin::BoolAnd, [equal, same], code);
        }
        if operation == Builtin::Different {
            code.push(Instruction::Primitive(output, Builtin::Not, vec![equal]));
        } else {
            code.push(Instruction::Primitive(
                output,
                Builtin::BoolAnd,
                vec![self.truth, equal],
            ));
        }
    }

    fn order(
        &mut self,
        operation: Builtin,
        output: Id,
        mut left: Range<Id>,
        mut right: Range<Id>,
        code: &mut Vec<Instruction>,
    ) {
        use Builtin::*;
        let strict = if matches!(operation, Less | LessEqual) {
            Less
        } else {
            Greater
        };
        let a = left.next().unwrap();
        let b = right.next().unwrap();
        let mut result = self.step(Kind::Bool, operation, [a, b], code);
        for (index, (a, b)) in left.zip(right).enumerate() {
            let last = index + 2 == self.width;
            let (a, b) = if last {
                // Flip the sign bit to order the highest limb as signed.
                (self.bias(a, code), self.bias(b, code))
            } else {
                (a, b)
            };
            let same = self.step(Kind::Bool, Equal, [a, b], code);
            let earlier = self.step(Kind::Bool, BoolAnd, [same, result], code);
            let decisive = self.step(Kind::Bool, strict, [a, b], code);
            if last {
                code.push(Instruction::Primitive(
                    output,
                    BoolOr,
                    vec![decisive, earlier],
                ));
            } else {
                result = self.step(Kind::Bool, BoolOr, [decisive, earlier], code);
            }
        }
    }

    fn bias(&mut self, value: Id, code: &mut Vec<Instruction>) -> Id {
        let value = self.step(Kind::Int, Builtin::Add, [value, self.sign], code);
        self.step(Kind::Int, Builtin::LimbLow, [value], code)
    }
}
