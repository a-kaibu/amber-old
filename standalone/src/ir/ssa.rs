use super::{Answer, Builtin, CommandImport, Kind, Op, Program, Value};
use num_bigint::BigInt;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::ops::Range;
use std::rc::Rc;

mod commands;
pub(super) mod limbs;

pub(super) type Id = usize;

const INLINE_LEAF_LIMIT: usize = 16;
const INLINE_FUNCTION_BUDGET: usize = 64;
// The ARM64 command adapter addresses 16-byte result slots with scaled loads.
const MAX_RECORD_SCALARS: usize = 2048;

pub(super) struct Module {
    pub(super) entry: usize,
    pub(super) functions: BTreeMap<usize, Function>,
    pub(super) imports: BTreeMap<usize, CommandImport>,
    pub(super) integer_words: Option<super::aot::integer_words::IntegerWords>,
}

impl Module {
    pub(super) fn lower(program: &Program, entry: usize) -> Answer<Self> {
        Self::lower_with_imports(program, entry, BTreeMap::new(), false)
    }

    pub(super) fn lower_with_imports(
        program: &Program,
        entry: usize,
        imports: BTreeMap<usize, CommandImport>,
        managed: bool,
    ) -> Answer<Self> {
        Self::lower_roots(program, &mut [entry], imports, managed)
    }

    pub(super) fn lower_roots(
        program: &Program,
        entries: &mut [usize],
        imports: BTreeMap<usize, CommandImport>,
        managed: bool,
    ) -> Answer<Self> {
        let mut functions = BTreeMap::new();
        let mut pending = entries.iter().copied().collect::<BTreeSet<_>>();
        let mut records = Records {
            shapes: BTreeMap::new(),
            managed,
        };
        while let Some(index) = pending.pop_first() {
            if functions.contains_key(&index) || imports.contains_key(&index) {
                continue;
            }
            let function = Function::lower(program, index, &mut records, &imports)
                .map_err(|error| format!("{}: {error}", program.symbols.signatures[index].name))?;
            function.body.callees(&mut pending);
            functions.insert(index, function);
        }
        let mut module = Self {
            entry: *entries.first().ok_or("no SSA entry points")?,
            functions,
            imports,
            integer_words: None,
        };
        module.fold_identical(entries);
        Ok(module)
    }

    pub(super) fn command_operations(
        &self,
    ) -> impl Iterator<Item = (usize, i32, usize, bool)> + '_ {
        self.imports
            .iter()
            .map(|(&index, &import)| {
                (
                    index,
                    import as i32,
                    import.arguments(),
                    matches!(
                        import.result(),
                        super::CommandResult::OptionInt | super::CommandResult::OptionText
                    ),
                )
            })
            .chain(self.integer_words.iter().flat_map(|words| {
                words
                    .operations
                    .iter()
                    .map(|(&index, &(opcode, arity))| (index, opcode, arity, false))
            }))
    }

    pub(super) fn integer_constants(&self) -> Option<&[String]> {
        self.integer_words
            .as_ref()
            .map(|words| words.constants.as_slice())
    }

    fn fold_identical(&mut self, entries: &mut [usize]) {
        let mut equivalents = BTreeMap::new();
        let mut aliases = BTreeMap::new();
        // AOT has no observable function addresses. Keep the first function in
        // source order when the ABI, definitions, calls and branches agree.
        for (&index, function) in &self.functions {
            let canonical = *equivalents.entry(function).or_insert(index);
            if canonical != index {
                aliases.insert(index, canonical);
            }
        }
        if aliases.is_empty() {
            return;
        }
        if let Some(canonical) = aliases.get(&self.entry) {
            self.entry = *canonical;
        }
        for entry in entries {
            if let Some(&canonical) = aliases.get(entry) {
                *entry = canonical;
            }
        }
        self.functions.retain(|index, function| {
            if aliases.contains_key(index) {
                return false;
            }
            function.body.retarget(&aliases);
            true
        });
    }
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Function {
    pub(super) parameters: usize,
    pub(super) returns: Vec<Kind>,
    pub(super) values: Vec<Definition>,
    pub(super) body: Block,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Operand {
    kind: Kind,
    pub(super) ids: Vec<Id>,
}

impl Operand {
    fn scalar(&self) -> Answer<Id> {
        match (self.kind, self.ids.as_slice()) {
            (Kind::Int | Kind::Bool | Kind::Text, [id]) => Ok(*id),
            _ => Err("expected a scalar SSA operand".into()),
        }
    }
}

struct Records {
    shapes: BTreeMap<usize, Vec<Kind>>,
    managed: bool,
}

impl Records {
    fn shape(&mut self, program: &Program, kind: Kind, depth: usize) -> Answer<Vec<Kind>> {
        match kind {
            Kind::Bool | Kind::Int => Ok(vec![kind]),
            Kind::Text if self.managed => Ok(vec![kind]),
            Kind::Record(record) => {
                if let Some(shape) = self.shapes.get(&record) {
                    return Ok(shape.clone());
                }
                if depth >= 64 {
                    return Err("AOT record nesting exceeds 64".into());
                }
                let mut shape = Vec::new();
                for field in &program.symbols.fields[record] {
                    shape.extend(self.shape(program, field.kind, depth + 1)?);
                    if shape.len() > MAX_RECORD_SCALARS {
                        return Err(format!("AOT record exceeds {MAX_RECORD_SCALARS} scalar fields"));
                    }
                }
                self.shapes.insert(record, shape.clone());
                Ok(shape)
            }
            Kind::Text => Err(
                "AOT record and function values must be Bool, Int or records of those types".into(),
            ),
        }
    }
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Definition {
    pub(super) kind: Kind,
    pub(super) constant: Option<Value>,
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
pub(super) struct Block {
    pub(super) code: Vec<Instruction>,
    pub(super) exit: Exit,
}

impl Block {
    fn callees(&self, functions: &mut BTreeSet<usize>) {
        for instruction in &self.code {
            match instruction {
                Instruction::Call(_, index, _) => {
                    functions.insert(*index);
                }
                Instruction::If { yes, no, .. } => {
                    yes.callees(functions);
                    no.callees(functions);
                }
                Instruction::Primitive(..) => {}
            }
        }
    }

    fn retarget(&mut self, aliases: &BTreeMap<usize, usize>) {
        for instruction in &mut self.code {
            match instruction {
                Instruction::Call(_, index, _) => {
                    if let Some(original) = aliases.get(index) {
                        *index = *original;
                    }
                }
                Instruction::If { yes, no, .. } => {
                    yes.retarget(aliases);
                    no.retarget(aliases);
                }
                Instruction::Primitive(..) => {}
            }
        }
    }
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Instruction {
    Primitive(Id, Builtin, Vec<Id>),
    Call(Vec<Id>, usize, Vec<Id>),
    If {
        condition: Id,
        yes: Block,
        no: Block,
        result: Option<Vec<Id>>,
    },
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Exit {
    Continue,
    Yield(Operand),
    Return(Operand),
    Unreachable,
    Restart(usize, Vec<Id>),
}

impl Function {
    fn lower(
        program: &Program,
        index: usize,
        records: &mut Records,
        imports: &BTreeMap<usize, CommandImport>,
    ) -> Answer<Self> {
        let function = &program.functions[index];
        let signature = &program.symbols.signatures[index];
        let mut lower = Lower {
            program,
            ops: &function.code,
            locals: vec![None; function.locals.len()],
            values: Vec::new(),
            records,
            imports,
            constants: BTreeMap::new(),
            primitives: vec![BTreeMap::new()],
            inline_remaining: INLINE_FUNCTION_BUDGET,
        };
        for (local, parameter) in signature.inputs.iter().enumerate() {
            lower.locals[local] = Some(lower.allocate(parameter.kind)?);
        }
        let parameters = lower.values.len();
        let returns = lower.records.shape(program, signature.output, 0)?;
        let body = lower.block(0, function.code.len())?;
        if matches!(body.exit, Exit::Continue | Exit::Yield(_)) {
            return Err(format!("SSA function {} can fall through", signature.name));
        }
        Ok(Self {
            parameters,
            returns,
            values: lower.values,
            body,
        })
    }

    pub(super) fn slots(&self) -> Slots {
        let mut lifetime = Lifetime {
            at: 0,
            first: vec![0; self.values.len()],
            last: vec![0; self.values.len()],
        };
        lifetime.block(&self.body);
        let mut definitions = self
            .values
            .iter()
            .enumerate()
            .filter(|(_, value)| value.constant.is_none())
            .map(|(id, _)| (lifetime.first[id], id))
            .collect::<Vec<_>>();
        definitions.sort_unstable();

        let mut active = BinaryHeap::<Reverse<(usize, usize)>>::new();
        let mut free = BTreeSet::new();
        let mut indexes = vec![None; self.values.len()];
        let mut count = 0;
        for (begin, id) in definitions {
            while let Some(&Reverse((end, slot))) = active.peek() {
                if end >= begin {
                    break;
                }
                active.pop();
                free.insert(slot);
            }
            let slot = free.pop_first().unwrap_or_else(|| {
                let slot = count;
                count += 1;
                slot
            });
            indexes[id] = Some(slot);
            active.push(Reverse((lifetime.last[id], slot)));
        }
        Slots { indexes, count }
    }
}

struct Lifetime {
    at: usize,
    first: Vec<usize>,
    last: Vec<usize>,
}

impl Lifetime {
    fn block(&mut self, block: &Block) {
        for instruction in &block.code {
            self.at += 1;
            match instruction {
                Instruction::Primitive(output, _, inputs) => {
                    self.use_values(inputs);
                    self.define(*output);
                }
                Instruction::Call(outputs, _, inputs) => {
                    self.use_values(inputs);
                    for output in outputs {
                        self.define(*output);
                    }
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.last[*condition] = self.at;
                    if let Some(outputs) = result {
                        for output in outputs {
                            self.define(*output);
                        }
                    }
                    self.block(yes);
                    self.block(no);
                    // Both arms write the merge value. Reserve its slot
                    // during both arms, including when it has no later use.
                    if let Some(outputs) = result {
                        self.use_values(outputs);
                    }
                }
            }
        }
        self.at += 1;
        match &block.exit {
            Exit::Yield(value) | Exit::Return(value) => self.use_values(&value.ids),
            Exit::Restart(_, arguments) => self.use_values(arguments),
            _ => {}
        }
    }

    fn use_values(&mut self, ids: &[Id]) {
        for id in ids {
            self.last[*id] = self.at;
        }
    }

    fn define(&mut self, id: Id) {
        self.first[id] = self.at;
        self.last[id] = self.at;
    }
}

pub(super) struct Slots {
    indexes: Vec<Option<usize>>,
    pub(super) count: usize,
}

impl Slots {
    pub(super) fn get(&self, id: Id) -> usize {
        self.indexes[id].expect("SSA non-constant value")
    }
}

struct Lower<'a> {
    program: &'a Program,
    ops: &'a [Op],
    locals: Vec<Option<Operand>>,
    values: Vec<Definition>,
    records: &'a mut Records,
    imports: &'a BTreeMap<usize, CommandImport>,
    constants: BTreeMap<ScalarConstant, Id>,
    primitives: Vec<BTreeMap<(Builtin, Vec<Id>), Id>>,
    inline_remaining: usize,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum ScalarConstant {
    Bool(bool),
    Int(Rc<BigInt>),
    Text(Rc<[u8]>),
}

impl<'a> Lower<'a> {
    fn define(&mut self, kind: Kind, constant: Option<Value>) -> Id {
        let id = self.values.len();
        self.values.push(Definition { kind, constant });
        id
    }

    fn constant(&mut self, value: Value) -> Answer<Operand> {
        let (kind, key) = match &value {
            Value::Bool(value) => (Kind::Bool, ScalarConstant::Bool(*value)),
            Value::Int(value) => (Kind::Int, ScalarConstant::Int(value.clone())),
            Value::Text(value) if self.records.managed => {
                (Kind::Text, ScalarConstant::Text(value.clone()))
            }
            _ => return Err("unsupported SSA constant".into()),
        };
        let id = if let Some(&id) = self.constants.get(&key) {
            id
        } else {
            let id = self.define(kind, Some(value));
            self.constants.insert(key, id);
            id
        };
        Ok(Operand {
            kind,
            ids: vec![id],
        })
    }

    fn allocate(&mut self, kind: Kind) -> Answer<Operand> {
        let shape = self.records.shape(self.program, kind, 0)?;
        let ids = shape
            .into_iter()
            .map(|scalar| self.define(scalar, None))
            .collect();
        Ok(Operand { kind, ids })
    }

    fn field(&mut self, value: Operand, field: usize) -> Answer<Operand> {
        let Kind::Record(layout) = value.kind else {
            return Err("SSA field access requires a record".into());
        };
        let fields = &self.program.symbols.fields[layout];
        let binding = fields.get(field).ok_or("unknown SSA record field")?;
        let mut offset = 0;
        for member in &fields[..field] {
            offset += self.records.shape(self.program, member.kind, 0)?.len();
        }
        let count = self.records.shape(self.program, binding.kind, 0)?.len();
        let ids = value
            .ids
            .get(offset..offset + count)
            .ok_or("invalid SSA record layout")?;
        Ok(Operand {
            kind: binding.kind,
            ids: ids.to_vec(),
        })
    }

    fn block(&mut self, mut at: usize, end: usize) -> Answer<Block> {
        let mut code = Vec::new();
        let mut stack = Vec::new();
        while at < end {
            match &self.ops[at] {
                Op::Local(local) => stack.push(
                    self.locals[*local]
                        .clone()
                        .ok_or("SSA local has no dominating definition")?,
                ),
                Op::Bind(local) => self.locals[*local] = Some(pop(&mut stack)?),
                Op::Constant(value) => stack.push(self.constant(value.clone())?),
                Op::Record { layout, fields } => {
                    let ids = arguments(&mut stack, *fields)?
                        .into_iter()
                        .flat_map(|field| field.ids)
                        .collect();
                    stack.push(Operand {
                        kind: Kind::Record(*layout),
                        ids,
                    });
                }
                Op::Field(field) => {
                    let base = pop(&mut stack)?;
                    stack.push(self.field(base, *field)?);
                }
                Op::Builtin(operation, count) => {
                    let arguments = arguments(&mut stack, *count)?
                        .iter()
                        .map(Operand::scalar)
                        .collect::<Answer<Vec<_>>>()?;
                    stack.push(self.primitive(*operation, arguments, &mut code)?);
                }
                Op::Call(callee, count) => {
                    let args = arguments(&mut stack, *count)?;
                    stack.push(self.call(*callee, args, &mut code)?);
                }
                Op::Branch {
                    when,
                    to,
                    yields_value,
                } => {
                    let condition = pop(&mut stack)?.scalar()?;
                    let (yes, no, join) = self.regions(at, *to, *when, end)?;
                    at = join;
                    if let Some(Value::Bool(test)) = &self.values[condition].constant {
                        let chosen = if *test { yes } else { no };
                        let branch = self.block(chosen.start, chosen.end)?;
                        code.extend(branch.code);
                        match branch.exit {
                            Exit::Yield(id) if *yields_value => stack.push(id),
                            Exit::Continue if !yields_value => {}
                            exit @ (Exit::Return(_) | Exit::Unreachable) if !yields_value => {
                                return Ok(Block { code, exit });
                            }
                            _ => return Err("invalid constant SSA branch result".into()),
                        }
                    } else {
                        let yes = self.conditional_block(yes)?;
                        let no = self.conditional_block(no)?;
                        let result = if *yields_value {
                            let (Exit::Yield(a), Exit::Yield(b)) = (&yes.exit, &no.exit) else {
                                return Err("SSA expression branches must yield a value".into());
                            };
                            if a.kind != b.kind {
                                return Err("SSA expression branches use different types".into());
                            }
                            let output = self.allocate(a.kind)?;
                            let result = output.ids.clone();
                            stack.push(output);
                            Some(result)
                        } else {
                            if matches!(yes.exit, Exit::Yield(_))
                                || matches!(no.exit, Exit::Yield(_))
                            {
                                return Err("SSA statement branches cannot yield a value".into());
                            }
                            None
                        };
                        let unreachable = !yields_value
                            && !matches!(yes.exit, Exit::Continue)
                            && !matches!(no.exit, Exit::Continue);
                        code.push(Instruction::If {
                            condition,
                            yes,
                            no,
                            result,
                        });
                        if unreachable {
                            return Ok(Block {
                                code,
                                exit: Exit::Unreachable,
                            });
                        }
                    }
                    continue;
                }
                Op::Return => {
                    let value = pop(&mut stack)?;
                    return Ok(Block {
                        code,
                        exit: Exit::Return(value),
                    });
                }
                _ => return Err("unsupported operation in scalar SSA".into()),
            }
            at += 1;
        }
        let exit = match stack.as_slice() {
            [] => Exit::Continue,
            [value] => Exit::Yield(value.clone()),
            _ => return Err("SSA block leaves more than one value".into()),
        };
        Ok(Block { code, exit })
    }

    fn conditional_block(&mut self, range: Range<usize>) -> Answer<Block> {
        // A definition made inside one arm does not dominate the other arm
        // or the continuation. A folded branch stays in the enclosing scope.
        self.primitives.push(BTreeMap::new());
        let block = self.block(range.start, range.end);
        self.primitives.pop();
        block
    }

    fn call(
        &mut self,
        callee: usize,
        arguments: Vec<Operand>,
        code: &mut Vec<Instruction>,
    ) -> Answer<Operand> {
        let function = &self.program.functions[callee];
        let ops = &function.code;
        if !self.imports.contains_key(&callee)
            && ops.len() <= INLINE_LEAF_LIMIT
            && ops.len() <= self.inline_remaining
            && inline_leaf(ops)
        {
            self.inline_remaining -= ops.len();
            let mut locals = vec![None; function.locals.len()];
            for (slot, operand) in locals.iter_mut().zip(arguments) {
                *slot = Some(operand);
            }
            let caller_ops = std::mem::replace(&mut self.ops, ops);
            let caller_locals = std::mem::replace(&mut self.locals, locals);
            let body = self.block(0, ops.len());
            self.ops = caller_ops;
            self.locals = caller_locals;
            let Block {
                code: instructions,
                exit: Exit::Return(value),
            } = body?
            else {
                return Err("inlined SSA leaf did not return".into());
            };
            code.extend(instructions);
            return Ok(value);
        }
        let args = arguments.into_iter().flat_map(|value| value.ids).collect();
        let value = self.allocate(self.program.symbols.signatures[callee].output)?;
        code.push(Instruction::Call(value.ids.clone(), callee, args));
        Ok(value)
    }

    fn primitive(
        &mut self,
        operation: Builtin,
        mut arguments: Vec<Id>,
        code: &mut Vec<Instruction>,
    ) -> Answer<Operand> {
        use Builtin::*;
        if matches!(operation, Add | Mul | Equal | IntEqual | Different) {
            arguments.sort_unstable();
        }
        let key = (operation, arguments);
        let pure = !matches!(operation, Fail | Solve);
        if pure
            && let Some(&id) = self
                .primitives
                .iter()
                .rev()
                .find_map(|scope| scope.get(&key))
        {
            return Ok(Operand {
                kind: self.values[id].kind,
                ids: vec![id],
            });
        }
        let kind = operation
            .output(
                &key.1
                    .iter()
                    .map(|id| self.values[*id].kind)
                    .collect::<Vec<_>>(),
            )
            .ok_or("invalid SSA primitive argument types")?;
        if !matches!(kind, Kind::Bool | Kind::Int) && !self.records.managed {
            return Err("AOT primitive results must be Bool or Int".into());
        }
        let folded = self.fold(operation, &key.1);
        let constant = if self.records.managed {
            folded.unwrap_or(None)
        } else {
            folded?
        };
        let id = if let Some(constant) = constant {
            self.constant(constant)?.scalar()?
        } else {
            let id = self.define(kind, None);
            code.push(Instruction::Primitive(id, operation, key.1.clone()));
            id
        };
        if pure {
            self.primitives.last_mut().unwrap().insert(key, id);
        }
        Ok(Operand {
            kind,
            ids: vec![id],
        })
    }

    fn regions(
        &self,
        branch: usize,
        alternate: usize,
        when: bool,
        end: usize,
    ) -> Answer<(Range<usize>, Range<usize>, usize)> {
        let merge = match alternate.checked_sub(1).and_then(|jump| self.ops.get(jump)) {
            Some(Op::Jump(merge))
                if alternate > branch + 1 && alternate <= *merge && *merge <= end =>
            {
                *merge
            }
            _ => return Err("invalid structured SSA branch".into()),
        };
        let fallthrough = branch + 1..alternate - 1;
        let taken = alternate..merge;
        Ok(if when {
            (taken, fallthrough, merge)
        } else {
            (fallthrough, taken, merge)
        })
    }

    fn fold(&self, operation: Builtin, operands: &[Id]) -> Answer<Option<Value>> {
        if matches!(operation, Builtin::Fail | Builtin::Solve) {
            return Ok(None);
        }
        let args: Option<Vec<_>> = operands
            .iter()
            .map(|id| self.values[*id].constant.clone())
            .collect();
        let Some(args) = args else {
            return Ok(None);
        };
        // Keep constant multiplication bounded during compilation. The
        // arbitrary-precision target can compute larger values at runtime.
        if args
            .iter()
            .any(|arg| matches!(arg, Value::Int(number) if number.bits() > 4096))
        {
            return Ok(None);
        }
        operation.run(&args, &mut crate::no_solver).map(Some)
    }
}

fn inline_leaf(ops: &[Op]) -> bool {
    use Builtin::*;
    let Some((Op::Return, body)) = ops.split_last() else {
        return false;
    };
    body.iter().all(|op| {
        matches!(
            op,
            Op::Local(_)
                | Op::Bind(_)
                | Op::Constant(Value::Int(_) | Value::Bool(_))
                | Op::Record { .. }
                | Op::Field(_)
                | Op::Builtin(
                    Add | Sub
                        | Mul
                        | Div
                        | Mod
                        | Neg
                        | Not
                        | Equal
                        | IntEqual
                        | Different
                        | Less
                        | LessEqual
                        | Greater
                        | GreaterEqual,
                    _
                )
        )
    })
}

fn pop(stack: &mut Vec<Operand>) -> Answer<Operand> {
    stack.pop().ok_or_else(|| "missing SSA operand".into())
}

fn arguments(stack: &mut Vec<Operand>, count: usize) -> Answer<Vec<Operand>> {
    let start = stack
        .len()
        .checked_sub(count)
        .ok_or("missing SSA call arguments")?;
    Ok(stack.split_off(start))
}
