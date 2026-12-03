use crate::{
    common::*,
    native::{self, Reg},
    wasm,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
pub struct Word(pub [u64; 3]);

impl Word {
    pub const A: Self = Self([0, 1, 0]);
    pub const B: Self = Self([0, 0, 1]);
    pub const SUM: Self = Self([0, 1, 1]);
    pub fn literal(n: u64) -> Self {
        Self([n, 0, 0])
    }
    pub fn constant(self) -> Option<u64> {
        (self.0[1..] == [0, 0]).then_some(self.0[0])
    }
    pub fn combine(self, rhs: Self, subtract: bool, mask: u64) -> Self {
        Self(std::array::from_fn(|i| {
            let a = self.0[i];
            let b = rhs.0[i];
            (if subtract {
                a.wrapping_sub(b)
            } else {
                a.wrapping_add(b)
            }) & mask
        }))
    }
    pub fn evaluate(self, a: u64, b: u64) -> u64 {
        self.0[0]
            .wrapping_add(self.0[1].wrapping_mul(a))
            .wrapping_add(self.0[2].wrapping_mul(b))
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    Input,
    Previous,
    Output,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Atom {
    pub region: Region,
    pub index: usize,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct Byte {
    constant: u8,
    terms: [Option<(Atom, u8)>; 2],
}

impl Byte {
    fn from_region(region: Region, index: usize) -> Self {
        Self {
            constant: 0,
            terms: [Some((Atom { region, index }, 1)), None],
        }
    }

    fn literal(constant: u8) -> Self {
        Self {
            constant,
            terms: [None; 2],
        }
    }

    fn combine(self, other: Self, subtract: bool) -> Result<Self, &'static str> {
        let mut map = BTreeMap::<Atom, u8>::new();
        for (atom, coefficient) in self.terms.into_iter().flatten() {
            map.insert(atom, coefficient);
        }
        for (atom, coefficient) in other.terms.into_iter().flatten() {
            let previous = map.entry(atom).or_default();
            *previous = if subtract {
                previous.wrapping_sub(coefficient)
            } else {
                previous.wrapping_add(coefficient)
            };
        }
        map.retain(|_, value| *value != 0);
        if map.len() > 2 {
            return Err("byte expression contains more than two distinct inputs");
        }
        let mut terms = map.into_iter();
        Ok(Self {
            constant: if subtract {
                self.constant.wrapping_sub(other.constant)
            } else {
                self.constant.wrapping_add(other.constant)
            },
            terms: [terms.next(), terms.next()],
        })
    }

    pub fn eval(self, input: &[u8], previous: &[u8], output: &[u8]) -> Option<u8> {
        let mut value = self.constant;
        for (atom, coefficient) in self.terms.into_iter().flatten() {
            let bank = match atom.region {
                Region::Input => input,
                Region::Previous => previous,
                Region::Output => output,
            };
            value = value.wrapping_add(bank.get(atom.index)?.wrapping_mul(coefficient));
        }
        Some(value)
    }
}
#[derive(Debug, Clone, Copy)]
enum Value {
    Word(Word),
    Byte(Byte),
    WideByte(Byte),
    Pointer(Region, usize),
    Unspecified,
}

const INVALID_VALUE: &str = "instruction observes an unmodeled or unspecified machine value";

impl Value {
    fn number(n: u64) -> Self {
        Self::Word(Word::literal(n))
    }
    fn word(self) -> Result<Word, &'static str> {
        match self {
            Self::Word(x) => Ok(x),
            Self::Byte(x) if x.terms == [None; 2] => Ok(Word::literal(x.constant.into())),
            _ => Err(INVALID_VALUE),
        }
    }
    fn constant(self) -> Result<u64, &'static str> {
        self.word()?
            .constant()
            .ok_or("symbolic control or address arithmetic outside the current profile")
    }
    fn byte(self) -> Result<Byte, &'static str> {
        match self {
            Self::Byte(x) | Self::WideByte(x) => Ok(x),
            Self::Word(x) => x
                .constant()
                .map(|n| Byte::literal(n as u8))
                .ok_or(INVALID_VALUE),
            _ => Err(INVALID_VALUE),
        }
    }
    fn arithmetic(
        self,
        rhs: Self,
        subtract: bool,
        mask: u64,
        len: usize,
    ) -> Result<Self, &'static str> {
        match self {
            Self::Pointer(write, offset) => {
                let step =
                    usize::try_from(rhs.constant()?).map_err(|_| "address increment too large")?;
                let result = if subtract {
                    offset.checked_sub(step)
                } else {
                    offset.checked_add(step)
                };
                match result {
                    Some(at) if at <= len => Ok(Self::Pointer(write, at)),
                    _ => Err("address arithmetic outside the approved region extent"),
                }
            }
            _ if mask == u32::MAX as u64
                && (matches!(self, Self::Byte(_) | Self::WideByte(_))
                    || matches!(rhs, Self::Byte(_) | Self::WideByte(_))) =>
            {
                Ok(Self::WideByte(self.byte()?.combine(rhs.byte()?, subtract)?))
            }
            _ => Ok(Self::Word(self.word()?.combine(
                rhs.word()?,
                subtract,
                mask,
            ))),
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Verified,
    Refuted,
    Unknown,
    Unsupported,
    Error,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub status: Status,
    pub obligation: String,
    pub entry: Option<Role>,
    pub offset: Option<usize>,
    pub length: Option<usize>,
    pub message: String,
}

impl Diagnostic {
    pub fn error(status: Status, id: &str, message: impl Into<String>) -> Self {
        Self {
            status,
            obligation: id.into(),
            entry: None,
            offset: None,
            length: None,
            message: message.into(),
        }
    }
    fn machine(
        status: Status,
        id: &str,
        entry: Role,
        offset: usize,
        len: usize,
        message: &str,
    ) -> Self {
        Self {
            status,
            obligation: id.into(),
            entry: Some(entry),
            offset: Some(offset),
            length: matches!(entry, Role::Copy | Role::UpSpan | Role::UpCommit).then_some(len),
            message: message.into(),
        }
    }
}

type Run<T> = Result<T, Diagnostic>;

#[derive(Debug, Copy, Clone)]
struct CallSite {
    callee: Role,
    offset: usize,
}

struct Memory {
    len: usize,
    previous: [Byte; CAP],
    output: [Byte; CAP],
    initialized: [bool; CAP],
    calls: Vec<CallSite>,
    vector_spans: Vec<(usize, usize)>,
}

impl Memory {
    fn new(len: usize) -> Self {
        Self {
            len,
            previous: std::array::from_fn(|at| Byte::from_region(Region::Previous, at)),
            output: std::array::from_fn(|at| Byte::from_region(Region::Output, at)),
            initialized: [false; CAP],
            calls: Vec::new(),
            vector_spans: Vec::new(),
        }
    }

    fn fault(&self, id: &str, role: Role, pc: usize, msg: &str) -> Diagnostic {
        Diagnostic::machine(Status::Refuted, id, role, pc, self.len, msg)
    }

    fn address(
        &self,
        addr: Value,
        write: bool,
        displacement: u32,
        role: Role,
        pc: usize,
    ) -> Run<(Region, usize)> {
        if let Value::Pointer(region, offset) = addr {
            let allowed = match (role, write, region) {
                (Role::Copy | Role::UpSpan, true, Region::Output) => true,
                (Role::Copy | Role::UpSpan, false, Region::Input) => true,
                (Role::UpSpan, false, Region::Previous) => true,
                _ => false,
            };
            if allowed
                && let Some(index) = offset.checked_add(displacement as usize)
                && index < self.len
            {
                return Ok((region, index));
            }
            return Err(self.fault(
                "region-access",
                role,
                pc,
                if write {
                    "write outside the approved output prefix"
                } else {
                    "read outside the approved initialized prefix"
                },
            ));
        }
        if matches!(role, Role::Add | Role::Start) {
            return Err(self.fault(
                "region-access",
                role,
                pc,
                "public contract declares no data accesses",
            ));
        }
        Err(Diagnostic::machine(
            Status::Unsupported,
            "address-origin",
            role,
            pc,
            self.len,
            "address does not have an approved logical-region origin",
        ))
    }

    fn load(&self, addr: Value, displacement: u32, role: Role, pc: usize) -> Run<Value> {
        let (region, index) = self.address(addr, false, displacement, role, pc)?;
        let value = if region == Region::Previous {
            self.previous[index]
        } else {
            Byte::from_region(region, index)
        };
        Ok(Value::Byte(value))
    }

    fn store(
        &mut self,
        addr: Value,
        value: Value,
        displacement: u32,
        role: Role,
        pc: usize,
    ) -> Run<()> {
        let (_, index) = self.address(addr, true, displacement, role, pc)?;
        self.output[index] = value.byte().map_err(|error| {
            Diagnostic::machine(Status::Unsupported, "byte-value", role, pc, self.len, error)
        })?;
        self.initialized[index] = true;
        Ok(())
    }

    fn callee(&mut self, callee: Role, args: &[Value], pc: usize) -> Run<()> {
        use Region::*;
        use Value::Pointer;
        // These summaries may only be used while deriving the composite entry's
        // obligations. Program::derive also mandates proofs of both actual callees.
        let well_formed = match (self.calls.len(), callee, args) {
            (
                0,
                Role::UpSpan,
                [
                    Pointer(Output, 0),
                    Pointer(Input, 0),
                    Pointer(Previous, 0),
                    count,
                ],
            )
            | (1, Role::Copy, [Pointer(Previous, 0), Pointer(Output, 0), count]) => {
                count.constant() == Ok(self.len as u64)
            }
            _ => false,
        };
        if !well_formed {
            return Err(self.fault("call-precondition", Role::UpCommit, pc,
                "expected the linked up_span followed by copy with the required disjoint, complete spans"));
        }
        match callee {
            Role::UpSpan => {
                for at in 0..self.len {
                    self.output[at] = Byte::from_region(Input, at)
                        .combine(self.previous[at], false)
                        .map_err(|e| self.fault("call-summary", Role::UpCommit, pc, e))?;
                    self.initialized[at] = true;
                }
            }
            Role::Copy => {
                if !self.initialized[..self.len].iter().all(|value| *value) {
                    return Err(self.fault(
                        "initialization",
                        Role::UpCommit,
                        pc,
                        "copy reads uninitialized restored bytes",
                    ));
                }
                self.previous[..self.len].copy_from_slice(&self.output[..self.len]);
            }
            _ => unreachable!("checked callee"),
        }
        self.calls.push(CallSite { callee, offset: pc });
        Ok(())
    }

    fn finish(&self, role: Role, pc: usize) -> Run<()> {
        if role == Role::UpCommit && self.calls.len() != 2 {
            return Err(self.fault(
                "call-sequence",
                role,
                pc,
                "both verified callees must run before return",
            ));
        }
        if matches!(role, Role::Copy | Role::UpSpan | Role::UpCommit)
            && !self.initialized[..self.len].iter().all(|value| *value)
        {
            return Err(self.fault(
                "initialization",
                role,
                pc,
                "output prefix must be initialized on return",
            ));
        }
        Ok(())
    }
}

fn arguments(role: Role, len: usize) -> Vec<Value> {
    use Region::*;
    use Value::{Pointer, Word as W};
    match role {
        Role::Start => Vec::new(),
        Role::Add => vec![W(Word::A), W(Word::B)],
        Role::Copy => vec![
            Pointer(Output, 0),
            Pointer(Input, 0),
            Value::number(len as u64),
        ],
        Role::UpSpan | Role::UpCommit => vec![
            Pointer(Output, 0),
            Pointer(Input, 0),
            Pointer(Previous, 0),
            Value::number(len as u64),
        ],
        _ => unreachable!("no proof execution for stream entries"),
    }
}
#[derive(Debug)]
pub enum Program {
    Native(BTreeMap<Role, native::Code>),
    Wasm(BTreeMap<Role, wasm::Code>),
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "relation")]
pub enum Claim {
    Word {
        actual: Word,
        expected: Word,
    },
    Byte {
        actual: Byte,
        expected: Byte,
    },
    VectorDispatch {
        blocks: usize,
    },
    Callee {
        role: Role,
    },
    Transition {
        lemma: crate::stream_proof::Lemma,
        case: u16,
    },
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct Obligation {
    pub id: String,
    pub entry: Role,
    pub offset: usize,
    pub length: Option<usize>,
    pub claim: Claim,
}

struct ResultValue {
    actual: Option<Word>,
    memory: Memory,
    offset: usize,
}

fn native_run(
    code: &BTreeMap<Role, native::Code>,
    root: Role,
    memory: Memory,
    fuel: usize,
) -> Run<ResultValue> {
    use native::Op::*;
    let mut memory = memory;
    let mut role = root;
    let mut pc = *code[&role].first_key_value().expect("validated entry").0;
    let mut regs = [Value::Unspecified; 5];
    for (reg, input) in [Reg::D, Reg::S, Reg::N, Reg::C]
        .into_iter()
        .zip(arguments(root, memory.len))
    {
        regs[reg as usize] = input;
    }
    let mut zero = None;
    let mut below = None;
    let mut vectors = [None; 2];
    // Linux process entry has an aligned stack and a writable return slot.
    // The SysV UpCommit entry has its caller's return address at rsp and an
    // exclusive stack frame below it. Only admitted push, pop and call use it.
    let mut continuation = None;
    let mut call_result = [false; 5];
    let mut called_add = false;
    let mut saved = Vec::new();
    let (a, d, s, n) = (
        Reg::A as usize,
        Reg::D as usize,
        Reg::S as usize,
        Reg::N as usize,
    );
    let len = memory.len;
    for _ in 0..fuel {
        let unsupported = |message| {
            Diagnostic::machine(Status::Unsupported, "machine-state", role, pc, len, message)
        };
        let (op, next) = code[&role].get(&pc).ok_or_else(|| {
            Diagnostic::machine(
                Status::Refuted,
                "control-flow",
                role,
                pc,
                len,
                "execution leaves the entry",
            )
        })?;
        let mut next = *next;
        if matches!(
            op,
            Add | Sub | Test(_) | Inc(_) | Dec(_) | AddByte | Call(_) | VectorAdvance(_)
        ) {
            below = None;
        }
        match *op {
            Mov(to, from) => {
                regs[to as usize] = regs[from as usize];
                call_result[to as usize] = call_result[from as usize];
            }
            Imm(to, value) => {
                regs[to as usize] = Value::number(value.into());
                call_result[to as usize] = false;
            }
            Add | Sub => {
                regs[a] = regs[a]
                    .arithmetic(regs[s], matches!(op, Sub), u64::MAX, len)
                    .map_err(unsupported)?;
                call_result[a] = false;
                zero = regs[a].constant().ok().map(|value| value == 0);
            }
            Test(reg) => zero = Some(regs[reg as usize].constant().map_err(unsupported)? == 0),
            Inc(reg) => {
                let index = reg as usize;
                regs[index] = regs[index]
                    .arithmetic(Value::number(1), false, u64::MAX, len)
                    .map_err(unsupported)?;
                call_result[index] = false;
                // Valid regions do not wrap. For abstract bases, the zero flag
                // is unavailable rather than guessing the pointer's bits.
                zero = regs[index].constant().ok().map(|value| value == 0);
            }
            Dec(reg) => {
                let at = reg as usize;
                regs[at] = regs[at]
                    .arithmetic(Value::number(1), true, u64::MAX, len)
                    .map_err(unsupported)?;
                call_result[at] = false;
                zero = regs[at].constant().ok().map(|value| value == 0);
            }
            Load => {
                regs[a] = memory.load(regs[s], 0, role, pc)?;
                call_result[a] = false;
            }
            Store => memory.store(regs[d], regs[a], 0, role, pc)?,
            AddByte => {
                // MOVZX establishes that the high bits of RAX are zero.
                // A byte add may use this representation only on that path.
                let Value::Byte(lhs) = regs[a] else {
                    return Err(unsupported("AL update requires known zero high bits"));
                };
                let rhs = memory
                    .load(regs[n], 0, role, pc)?
                    .byte()
                    .map_err(unsupported)?;
                let byte = lhs.combine(rhs, false).map_err(unsupported)?;
                regs[a] = Value::Byte(byte);
                call_result[a] = false;
                zero = regs[a].constant().ok().map(|value| value == 0);
            }
            Push(reg) => {
                if role != Role::UpCommit || saved.len() == 8 {
                    return Err(memory.fault(
                        "stack-bounds",
                        role,
                        pc,
                        "push outside the approved private stack frame",
                    ));
                }
                saved.push(regs[reg as usize]);
            }
            Pop(reg) => {
                regs[reg as usize] = saved.pop().ok_or_else(|| {
                    memory.fault(
                        "stack-bounds",
                        role,
                        pc,
                        "pop reaches the saved return address",
                    )
                })?;
                call_result[reg as usize] = false;
            }
            Jump(on_zero, to) => {
                if zero.ok_or_else(|| unsupported("undefined or symbolic ZF at branch"))? == on_zero
                {
                    next = to;
                }
            }
            Call(to) => {
                if role == Role::UpCommit {
                    if saved.len() % 2 != 1 {
                        return Err(memory.fault(
                            "abi-alignment",
                            role,
                            pc,
                            "SysV call requires a 16-byte aligned stack",
                        ));
                    }
                    let callee = [Role::UpSpan, Role::Copy]
                        .into_iter()
                        .find(|role| {
                            code[role]
                                .first_key_value()
                                .is_some_and(|(start, _)| *start == to)
                        })
                        .ok_or_else(|| {
                            memory.fault(
                                "call-target",
                                role,
                                pc,
                                "no approved contract for the actual call target",
                            )
                        })?;
                    let inputs = [regs[d], regs[s], regs[n], regs[Reg::C as usize]];
                    let arguments = if callee == Role::Copy {
                        &inputs[..3]
                    } else {
                        &inputs[..]
                    };
                    memory.callee(callee, arguments, pc)?;
                    regs = [Value::Unspecified; 5];
                    zero = None;
                } else if role != Role::Start || continuation.is_some() || called_add {
                    return Err(unsupported("unmodeled call or stack alignment"));
                } else {
                    called_add = true;
                    continuation = Some(next);
                    role = Role::Add;
                    next = to;
                }
            }
            Ret => {
                if let Some(restore) = continuation.take() {
                    call_result[a] = true;
                    role = Role::Start;
                    next = restore;
                } else {
                    if root == Role::Start {
                        return Err(Diagnostic::machine(
                            Status::Refuted,
                            "entry-return",
                            role,
                            pc,
                            len,
                            "Linux entry cannot return",
                        ));
                    }
                    if !saved.is_empty() {
                        return Err(memory.fault(
                            "stack-restore",
                            role,
                            pc,
                            "return address is not at the entry stack pointer",
                        ));
                    }
                    memory.finish(root, pc)?;
                    let actual = if root == Role::Add {
                        Some(regs[a].word().map_err(unsupported)?)
                    } else {
                        None
                    };
                    return Ok(ResultValue {
                        actual,
                        memory,
                        offset: pc,
                    });
                }
            }
            Syscall => {
                if role != Role::Start
                    || continuation.is_some()
                    || regs[a].constant().map_err(unsupported)? != 60
                {
                    return Err(unsupported(
                        "only Linux exit from the startup entry is supported",
                    ));
                }
                if !call_result[d] {
                    return Err(Diagnostic::machine(
                        Status::Refuted,
                        "entry-call-result",
                        role,
                        pc,
                        len,
                        "Linux exit status must come from the reached add entry's return value",
                    ));
                }
                let result = regs[d].constant().map_err(unsupported)? & 255;
                return Ok(ResultValue {
                    actual: Some(Word::literal(result)),
                    memory,
                    offset: pc,
                });
            }
            Nop => {}
            VectorCompare => {
                let value = regs[Reg::C as usize].constant().map_err(unsupported)?;
                below = Some(value < native::VECTOR_BYTES);
                zero = Some(value == native::VECTOR_BYTES);
            }
            VectorJump {
                below: conditional,
                to,
            } => {
                if !conditional
                    || below.ok_or_else(|| unsupported("undefined carry flag at vector branch"))?
                {
                    next = to;
                }
            }
            VectorLoad { bank, base } => {
                let mut lanes = [Byte::literal(0); native::VECTOR_BYTES as usize];
                for (i, lane) in lanes.iter_mut().enumerate() {
                    *lane = memory
                        .load(regs[base as usize], i as u32, role, pc)?
                        .byte()
                        .map_err(unsupported)?;
                }
                vectors[bank] = Some(lanes);
            }
            VectorStore => {
                let lanes = vectors[0].ok_or_else(|| unsupported("uninitialized XMM0"))?;
                let (_, offset) = memory.address(regs[d], true, 0, role, pc)?;
                memory.vector_spans.push((pc, offset));
                for (i, lane) in lanes.into_iter().enumerate() {
                    memory.store(regs[d], Value::Byte(lane), i as u32, role, pc)?;
                }
            }
            VectorAdd { subtract } => {
                let mut lanes = vectors[0].ok_or_else(|| unsupported("uninitialized XMM0"))?;
                let rhs = vectors[1].ok_or_else(|| unsupported("uninitialized XMM1"))?;
                for (l, r) in lanes.iter_mut().zip(rhs) {
                    *l = l.combine(r, subtract).map_err(unsupported)?;
                }
                vectors[0] = Some(lanes);
            }
            VectorAdvance(reg) => {
                let i = reg as usize;
                regs[i] = regs[i]
                    .arithmetic(
                        Value::number(native::VECTOR_BYTES),
                        reg == Reg::C,
                        u64::MAX,
                        len,
                    )
                    .map_err(unsupported)?;
                zero = regs[i].constant().ok().map(|value| value == 0);
                call_result[i] = false;
            }
            NearJump(..) | Stream(_) => {
                return Err(unsupported("no proof semantics for stream instruction"));
            }
        }
        pc = next;
    }
    Err(Diagnostic::machine(
        Status::Unknown,
        "termination",
        role,
        pc,
        len,
        "instruction budget exhausted with a live path",
    ))
}

fn wasm_run(code: &wasm::Code, root: Role, memory: Memory, fuel: usize) -> Run<ResultValue> {
    use wasm::Op::*;
    let mut memory = memory;
    let mut locals = arguments(root, memory.len);
    let mut stack: Vec<Value> = Vec::new();
    let mut pc = 0;
    let len = memory.len;
    for _ in 0..fuel {
        let insn = &code[pc];
        let at = insn.offset;
        let unsupported = |message| {
            Diagnostic::machine(Status::Unsupported, "machine-state", root, at, len, message)
        };
        let pop = |stack: &mut Vec<Value>| {
            stack
                .pop()
                .ok_or_else(|| unsupported("invalid operand stack"))
        };
        let mut next = pc + 1;
        match insn.op {
            Get(i) => stack.push(locals[i]),
            Set(i) => locals[i] = pop(&mut stack)?,
            Tee(i) => {
                locals[i] = *stack
                    .last()
                    .ok_or_else(|| unsupported("invalid operand stack"))?
            }
            I32Const(n) => stack.push(Value::number(n.into())),
            I32Add | I32Sub | I64Add | I64Sub => {
                let rhs = pop(&mut stack)?;
                let lhs = pop(&mut stack)?;
                let mask = if matches!(insn.op, I32Add | I32Sub) {
                    u32::MAX as u64
                } else {
                    u64::MAX
                };
                let v = lhs
                    .arithmetic(rhs, matches!(insn.op, I32Sub | I64Sub), mask, len)
                    .map_err(unsupported)?;
                stack.push(v);
            }
            I32Eqz => {
                let value = pop(&mut stack)?.constant().map_err(unsupported)?;
                stack.push(Value::number(u64::from(value == 0)));
            }
            Load8(disp) => {
                let addr = pop(&mut stack)?;
                stack.push(memory.load(addr, disp, root, at)?);
            }
            Store8(disp) => {
                let value = pop(&mut stack)?;
                let addr = pop(&mut stack)?;
                memory.store(addr, value, disp, root, at)?;
            }
            If(to) => {
                if pop(&mut stack)?.constant().map_err(unsupported)? == 0 {
                    next = to;
                }
            }
            BrIf(to) => {
                if pop(&mut stack)?.constant().map_err(unsupported)? != 0 {
                    next = to;
                }
            }
            Call(callee) => {
                let count = if callee == Role::Copy { 3 } else { 4 };
                let from = stack
                    .len()
                    .checked_sub(count)
                    .ok_or_else(|| unsupported("missing Wasm call operands"))?;
                memory.callee(callee, &stack[from..], at)?;
                stack.truncate(from);
            }
            Return => {
                memory.finish(root, at)?;
                let actual = if root == Role::Add {
                    Some(pop(&mut stack)?.word().map_err(unsupported)?)
                } else {
                    None
                };
                return Ok(ResultValue {
                    actual,
                    memory,
                    offset: at,
                });
            }
            Loop | End | Nop => {}
            Const64(_) | WordMemory { .. } | StreamNumber(_) => {
                return Err(unsupported("no proof semantics for stream instruction"));
            }
        }
        pc = next;
    }
    let at = code
        .get(pc)
        .map_or_else(|| code.last().unwrap().offset, |op| op.offset);
    Err(Diagnostic::machine(
        Status::Unknown,
        "termination",
        root,
        at,
        len,
        "instruction budget exhausted with a live path",
    ))
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeRange {
    pub offset: usize,
    pub end: usize,
}
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectCall {
    pub entry: Role,
    pub offset: usize,
    pub callee: Role,
}

pub fn region_map(program: &Program) -> (BTreeMap<Role, CodeRange>, Vec<DirectCall>) {
    let mut calls = Vec::new();
    let entries = match program {
        Program::Native(roles) => {
            let starts: BTreeMap<_, _> = roles
                .iter()
                .map(|(&role, body)| (*body.first_key_value().unwrap().0, role))
                .collect();
            roles
                .iter()
                .map(|(&entry, body)| {
                    for (&offset, (op, _)) in body {
                        if let native::Op::Call(target) = op {
                            calls.push(DirectCall {
                                offset,
                                entry,
                                callee: starts[target],
                            });
                        }
                    }
                    (
                        entry,
                        CodeRange {
                            offset: *body.first_key_value().unwrap().0,
                            end: body.last_key_value().unwrap().1.1,
                        },
                    )
                })
                .collect()
        }
        Program::Wasm(roles) => roles
            .iter()
            .map(|(&entry, body)| {
                calls.extend(body.iter().filter_map(|instruction| match instruction.op {
                    wasm::Op::Call(callee) => Some(DirectCall {
                        entry,
                        offset: instruction.offset,
                        callee,
                    }),
                    _ => None,
                }));
                // The expression's final end opcode occupies one byte.
                (
                    entry,
                    CodeRange {
                        offset: body[0].offset,
                        end: body.last().unwrap().offset + 1,
                    },
                )
            })
            .collect(),
    };
    (entries, calls)
}

impl Program {
    fn run(&self, role: Role, len: usize, fuel: usize) -> Run<ResultValue> {
        let memory = Memory::new(len);
        match self {
            Self::Native(code) => native_run(code, role, memory, fuel),
            Self::Wasm(code) => wasm_run(&code[&role], role, memory, fuel),
        }
    }

    pub fn capacity(&self) -> usize {
        let composite = match self {
            Self::Native(code) => code.contains_key(&Role::UpCommit),
            Self::Wasm(code) => code.contains_key(&Role::UpCommit),
        };
        if composite { CAP } else { Stage::P0.capacity() }
    }

    fn buffer_claims(
        &self,
        role: Role,
        len: usize,
        fuel: usize,
    ) -> Run<(ResultValue, Vec<Obligation>)> {
        let value = self.run(role, len, fuel)?;
        let capacity = self.capacity();
        let mut result = Vec::new();
        // In P1, range checks reject every write beyond len, even when the
        // physical buffer is larger. Such a suffix has no equality solver step.
        let slots = if capacity == CAP { len } else { capacity };
        for at in 0..slots {
            let old_output = Byte::from_region(Region::Output, at);
            let old_previous = Byte::from_region(Region::Previous, at);
            let expected = if at >= len {
                old_output
            } else if role == Role::Copy {
                Byte::from_region(Region::Input, at)
            } else {
                Byte::from_region(Region::Input, at)
                    .combine(old_previous, false)
                    .expect("two distinct byte influences")
            };
            for (name, actual, wanted) in [
                ("byte", value.memory.output[at], expected),
                (
                    "previous",
                    value.memory.previous[at],
                    if at < len { expected } else { old_previous },
                ),
            ]
            .into_iter()
            .take(if role == Role::UpCommit { 2 } else { 1 })
            {
                result.push(Obligation {
                    id: format!("{}.length-{len}.{name}-{at}", role.name()),
                    entry: role,
                    offset: value.offset,
                    length: Some(len),
                    claim: Claim::Byte {
                        actual,
                        expected: wanted,
                    },
                });
            }
        }
        if role == Role::UpSpan
            && matches!(self, Self::Native(entries)
            if entries[&Role::UpSpan].values().any(|(op, _)| *op == native::Op::VectorStore))
        {
            let blocks = len / native::VECTOR_BYTES as usize;
            if !value
                .memory
                .vector_spans
                .iter()
                .map(|(_, offset)| *offset)
                .eq((0..blocks).map(|index| index * native::VECTOR_BYTES as usize))
            {
                return Err(Diagnostic::machine(
                    Status::Unsupported,
                    "vector-dispatch",
                    role,
                    value
                        .memory
                        .vector_spans
                        .last()
                        .map_or(value.offset, |(at, _)| *at),
                    len,
                    "executed vector stores do not cover the required complete 16-byte blocks",
                ));
            }
            result.push(Obligation {
                id: format!("up_span.length-{len}.sse2-dispatch"),
                entry: role,
                offset: value.offset,
                length: Some(len),
                claim: Claim::VectorDispatch { blocks },
            });
        }
        for site in &value.memory.calls {
            result.push(Obligation {
                id: format!("{}.length-{len}.callee-{}", role.name(), site.callee.name()),
                entry: role,
                offset: site.offset,
                length: Some(len),
                claim: Claim::Callee { role: site.callee },
            });
        }
        Ok((value, result))
    }

    pub fn derive(&self, fuel: usize) -> Run<Vec<Obligation>> {
        let mut result = Vec::new();
        let check_word = |role, id: &str, expected| -> Run<Obligation> {
            let value = self.run(role, 0, fuel)?;
            Ok(Obligation {
                id: id.into(),
                entry: role,
                offset: value.offset,
                length: None,
                claim: Claim::Word {
                    actual: value.actual.expect("value-producing entry"),
                    expected,
                },
            })
        };
        result.push(check_word(Role::Add, "add.all-u64", Word::SUM)?);
        if matches!(self, Self::Native(entries) if entries.contains_key(&Role::Start)) {
            result.push(check_word(
                Role::Start,
                "entry.linux-exit-status",
                Word::literal(1),
            )?);
        }
        let roles: &[Role] = if self.capacity() == CAP {
            &[Role::Copy, Role::UpSpan, Role::UpCommit]
        } else {
            &[Role::Copy]
        };
        // Establish every callee's contract over the complete length domain
        // before including the commit obligations that apply their summaries.
        for &role in roles {
            for n in 0..=self.capacity() {
                result.extend(self.buffer_claims(role, n, fuel)?.1);
            }
        }
        for fact in crate::stream_proof::derive(self, fuel)? {
            let id = format!("{}.{:?}.{}", fact.role.name(), fact.lemma, fact.case);
            if let Some((offset, length)) = fact.callee {
                result.push(Obligation {
                    id: format!("{id}.callee"),
                    entry: fact.role,
                    offset,
                    length: Some(length),
                    claim: Claim::Callee {
                        role: Role::UpCommit,
                    },
                });
            }
            result.push(Obligation {
                id,
                entry: fact.role,
                offset: fact.offset,
                length: None,
                claim: Claim::Transition {
                    lemma: fact.lemma,
                    case: fact.case,
                },
            });
        }
        Ok(result)
    }

    pub fn model_stream(&self, operations: Vec<crate::up::Operation>) -> Answer<serde_json::Value> {
        crate::stream_proof::model(self, operations)
    }

    pub fn model_add(&self, a: u64, b: u64) -> Run<u64> {
        Ok(self.run(Role::Add, 0, FUEL)?.actual.unwrap().evaluate(a, b))
    }

    pub fn model_copy(&self, len: usize, input: &[u8], output: &[u8]) -> Run<Vec<u8>> {
        Ok(
            self.run(Role::Copy, len, FUEL)?.memory.output[..self.capacity()]
                .iter()
                .map(|byte| {
                    byte.eval(input, &[], output)
                        .expect("validated buffer shape")
                })
                .collect(),
        )
    }

    pub fn model_up(
        &self,
        role: Role,
        len: usize,
        input: &[u8],
        previous: &[u8],
        output: &[u8],
    ) -> Run<(Vec<u8>, Vec<u8>)> {
        if role == Role::UpCommit {
            for callee in [Role::Copy, Role::UpSpan] {
                for item in self.buffer_claims(callee, len, FUEL)?.1 {
                    if let Claim::Byte { actual, expected } = item.claim
                        && actual != expected
                    {
                        return Err(Diagnostic::machine(
                            Status::Refuted,
                            "callee-correctness",
                            callee,
                            item.offset,
                            len,
                            "the actual callee violates the composition premise",
                        ));
                    }
                }
            }
        }
        let value = self.run(role, len, FUEL)?.memory;
        let evaluate = |values: &[Byte]| {
            values
                .iter()
                .map(|byte| {
                    byte.eval(input, previous, output)
                        .expect("validated buffer shape")
                })
                .collect()
        };
        Ok((evaluate(&value.output), evaluate(&value.previous)))
    }
}
