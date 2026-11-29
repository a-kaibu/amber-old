use super::{Answer, Builtin, Kind, Op, Program, Value};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::ops::Range;

pub(super) type Id = usize;

pub(super) struct Module {
    pub(super) entry: usize,
    pub(super) functions: BTreeMap<usize, Function>,
}

impl Module {
    pub(super) fn lower(program: &Program, entry: usize) -> Answer<Self> {
        let mut functions = BTreeMap::new();
        let mut pending = BTreeSet::from([entry]);
        while let Some(index) = pending.pop_first() {
            if functions.contains_key(&index) {
                continue;
            }
            let function = Function::lower(program, index)?;
            function.body.callees(&mut pending);
            functions.insert(index, function);
        }
        Ok(Self { entry, functions })
    }
}

pub(super) struct Function {
    pub(super) parameters: usize,
    pub(super) values: Vec<Definition>,
    pub(super) body: Block,
}

pub(super) struct Definition {
    pub(super) kind: Kind,
    pub(super) constant: Option<Value>,
}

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
}

pub(super) enum Instruction {
    Primitive(Id, Builtin, Vec<Id>),
    Call(Id, usize, Vec<Id>),
    If {
        condition: Id,
        yes: Block,
        no: Block,
        result: Option<Id>,
    },
}

pub(super) enum Exit {
    Continue,
    Yield(Id),
    Return(Id),
    Unreachable,
}

impl Function {
    fn lower(program: &Program, index: usize) -> Answer<Self> {
        let function = &program.functions[index];
        let signature = &program.symbols.signatures[index];
        let mut lower = Lower {
            program,
            ops: &function.code,
            locals: vec![None; function.locals.len()],
            values: Vec::new(),
        };
        for (local, parameter) in signature.inputs.iter().enumerate() {
            lower.locals[local] = Some(lower.define(parameter.kind, None));
        }
        let body = lower.block(0, function.code.len())?;
        if matches!(body.exit, Exit::Continue | Exit::Yield(_)) {
            return Err(format!("SSA function {} can fall through", signature.name));
        }
        Ok(Self {
            parameters: signature.inputs.len(),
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
                Instruction::Primitive(output, _, inputs)
                | Instruction::Call(output, _, inputs) => {
                    for input in inputs {
                        self.last[*input] = self.at;
                    }
                    self.define(*output);
                }
                Instruction::If {
                    condition,
                    yes,
                    no,
                    result,
                } => {
                    self.last[*condition] = self.at;
                    if let Some(output) = result {
                        self.define(*output);
                    }
                    self.block(yes);
                    self.block(no);
                    // Both arms write the merge value. Reserve its slot
                    // during both arms, including when it has no later use.
                    if let Some(output) = result {
                        self.last[*output] = self.at;
                    }
                }
            }
        }
        self.at += 1;
        if let Exit::Yield(id) | Exit::Return(id) = block.exit {
            self.last[id] = self.at;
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
    locals: Vec<Option<Id>>,
    values: Vec<Definition>,
}

impl Lower<'_> {
    fn define(&mut self, kind: Kind, constant: Option<Value>) -> Id {
        let id = self.values.len();
        self.values.push(Definition { kind, constant });
        id
    }

    fn block(&mut self, mut at: usize, end: usize) -> Answer<Block> {
        let mut code = Vec::new();
        let mut stack = Vec::new();
        while at < end {
            match &self.ops[at] {
                Op::Local(local) => {
                    stack.push(self.locals[*local].ok_or("SSA local has no dominating definition")?)
                }
                Op::Bind(local) => self.locals[*local] = Some(pop(&mut stack)?),
                Op::Constant(value) => {
                    let kind = match value {
                        Value::Bool(_) => Kind::Bool,
                        Value::Int(_) => Kind::Int,
                        _ => return Err("unsupported SSA constant".into()),
                    };
                    stack.push(self.define(kind, Some(value.clone())));
                }
                Op::Builtin(operation, count) => {
                    let arguments = arguments(&mut stack, *count)?;
                    let kind = operation
                        .output(
                            &arguments
                                .iter()
                                .map(|id| self.values[*id].kind)
                                .collect::<Vec<_>>(),
                        )
                        .ok_or("invalid SSA primitive argument types")?;
                    let constant = self.fold(*operation, &arguments)?;
                    let id = self.define(kind, constant);
                    if self.values[id].constant.is_none() {
                        code.push(Instruction::Primitive(id, *operation, arguments));
                    }
                    stack.push(id);
                }
                Op::Call(callee, count) => {
                    let arguments = arguments(&mut stack, *count)?;
                    let id = self.define(self.program.symbols.signatures[*callee].output, None);
                    code.push(Instruction::Call(id, *callee, arguments));
                    stack.push(id);
                }
                Op::Branch {
                    when,
                    to,
                    yields_value,
                } => {
                    let condition = pop(&mut stack)?;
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
                        let yes = self.block(yes.start, yes.end)?;
                        let no = self.block(no.start, no.end)?;
                        let result = if *yields_value {
                            let (Exit::Yield(a), Exit::Yield(b)) = (&yes.exit, &no.exit) else {
                                return Err("SSA expression branches must yield a value".into());
                            };
                            let kind = self.values[*a].kind;
                            if kind != self.values[*b].kind {
                                return Err("SSA expression branches use different types".into());
                            }
                            let output = self.define(kind, None);
                            stack.push(output);
                            Some(output)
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
                    let id = pop(&mut stack)?;
                    return Ok(Block {
                        code,
                        exit: Exit::Return(id),
                    });
                }
                _ => return Err("unsupported operation in scalar SSA".into()),
            }
            at += 1;
        }
        let exit = match stack.as_slice() {
            [] => Exit::Continue,
            [id] => Exit::Yield(*id),
            _ => return Err("SSA block leaves more than one value".into()),
        };
        Ok(Block { code, exit })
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

fn pop(stack: &mut Vec<Id>) -> Answer<Id> {
    stack.pop().ok_or_else(|| "missing SSA operand".into())
}

fn arguments(stack: &mut Vec<Id>, count: usize) -> Answer<Vec<Id>> {
    let start = stack
        .len()
        .checked_sub(count)
        .ok_or("missing SSA call arguments")?;
    Ok(stack.split_off(start))
}
