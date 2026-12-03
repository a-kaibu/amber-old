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

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
pub enum Byte {
    Input(usize),
    OldOutput(usize),
    Constant(u8),
}

impl Byte {
    pub fn eval(self, input: &[u8; CAP], output: &[u8; CAP]) -> Option<u8> {
        match self {
            Byte::Input(i) => input.get(i).copied(),
            Byte::OldOutput(i) => output.get(i).copied(),
            Byte::Constant(x) => Some(x),
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum Value {
    Word(Word),
    Byte(Byte),
    Pointer(bool, usize),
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
            Self::Byte(Byte::Constant(x)) => Ok(Word::literal(x.into())),
            _ => Err(INVALID_VALUE),
        }
    }
    fn constant(self) -> Result<u64, &'static str> {
        self.word()?
            .constant()
            .ok_or("symbolic control or address arithmetic outside P0")
    }
    fn byte(self) -> Result<Byte, &'static str> {
        match self {
            Self::Byte(x) => Ok(x),
            Self::Word(x) => x
                .constant()
                .map(|n| Byte::Constant(n as u8))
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
            length: (entry == Role::Copy).then_some(len),
            message: message.into(),
        }
    }
}

type Run<T> = Result<T, Diagnostic>;

struct Memory {
    len: usize,
    output: [Byte; CAP],
}

impl Memory {
    fn new(len: usize) -> Self {
        Self {
            len,
            output: std::array::from_fn(Byte::OldOutput),
        }
    }
    fn address(
        &self,
        addr: Value,
        write: bool,
        displacement: u32,
        role: Role,
        pc: usize,
    ) -> Run<usize> {
        if let Value::Pointer(region, offset) = addr
            && role == Role::Copy
            && region == write
            && let Some(index) = offset.checked_add(displacement as usize)
            && index < self.len
        {
            return Ok(index);
        }
        if role != Role::Copy || matches!(addr, Value::Pointer(..)) {
            return Err(Diagnostic::machine(
                Status::Refuted,
                "region-access",
                role,
                pc,
                self.len,
                if write {
                    "write outside permitted initialized-output prefix"
                } else {
                    "read outside initialized input prefix"
                },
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
        Ok(Value::Byte(Byte::Input(self.address(
            addr,
            false,
            displacement,
            role,
            pc,
        )?)))
    }
    fn store(
        &mut self,
        addr: Value,
        value: Value,
        displacement: u32,
        role: Role,
        pc: usize,
    ) -> Run<()> {
        let index = self.address(addr, true, displacement, role, pc)?;
        self.output[index] = value.byte().map_err(|error| {
            Diagnostic::machine(Status::Unsupported, "byte-value", role, pc, self.len, error)
        })?;
        Ok(())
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
    Word { actual: Word, expected: Word },
    Byte { actual: Byte, expected: Byte },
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
    let mut regs = [Value::Unspecified; 4];
    match root {
        Role::Start => {}
        Role::Add => {
            regs[Reg::D as usize] = Value::Word(Word::A);
            regs[Reg::S as usize] = Value::Word(Word::B);
        }
        Role::Copy => {
            regs[Reg::D as usize] = Value::Pointer(true, 0);
            regs[Reg::S as usize] = Value::Pointer(false, 0);
            regs[Reg::N as usize] = Value::number(memory.len as u64);
        }
    }
    let mut zero = None;
    // The profile starts with rsp % 16 == 0 and a writable stack word below
    // the Linux entry stack. The only direct call pushes its actual continuation.
    // No admitted instruction can otherwise access rsp or callee-saved registers.
    let mut continuation = None;
    let mut call_result = [false; 4];
    let mut called_add = false;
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
            Test => zero = Some(regs[n].constant().map_err(unsupported)? == 0),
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
            Dec => {
                regs[n] = regs[n]
                    .arithmetic(Value::number(1), true, u64::MAX, len)
                    .map_err(unsupported)?;
                call_result[n] = false;
                zero = regs[n].constant().ok().map(|value| value == 0);
            }
            Load => {
                regs[a] = memory.load(regs[s], 0, role, pc)?;
                call_result[a] = false;
            }
            Store => memory.store(regs[d], regs[a], 0, role, pc)?,
            Jump(on_zero, to) => {
                if zero.ok_or_else(|| unsupported("undefined or symbolic ZF at branch"))? == on_zero
                {
                    next = to;
                }
            }
            Call(to) => {
                if role != Role::Start || continuation.is_some() || called_add {
                    return Err(unsupported("unmodeled call or stack alignment"));
                }
                called_add = true;
                continuation = Some(next);
                role = Role::Add;
                next = to;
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
    let mut locals = if root == Role::Add {
        vec![Value::Word(Word::A), Value::Word(Word::B)]
    } else {
        vec![
            Value::Pointer(true, 0),
            Value::Pointer(false, 0),
            Value::number(memory.len as u64),
        ]
    };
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
            Return => {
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

impl Program {
    fn run(&self, role: Role, len: usize, fuel: usize) -> Run<ResultValue> {
        let memory = Memory::new(len);
        match self {
            Self::Native(code) => native_run(code, role, memory, fuel),
            Self::Wasm(code) => wasm_run(&code[&role], role, memory, fuel),
        }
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
        if matches!(self, Self::Native(_)) {
            result.push(check_word(
                Role::Start,
                "entry.linux-exit-status",
                Word::literal(1),
            )?);
        }
        for n in 0..=CAP {
            let value = self.run(Role::Copy, n, fuel)?;
            for (at, actual) in value.memory.output.into_iter().enumerate() {
                let expected = if at < n {
                    Byte::Input(at)
                } else {
                    Byte::OldOutput(at)
                };
                result.push(Obligation {
                    id: format!("copy.length-{n}.byte-{at}"),
                    entry: Role::Copy,
                    offset: value.offset,
                    length: Some(n),
                    claim: Claim::Byte { actual, expected },
                });
            }
        }
        Ok(result)
    }

    pub fn model_add(&self, a: u64, b: u64) -> Run<u64> {
        Ok(self.run(Role::Add, 0, FUEL)?.actual.unwrap().evaluate(a, b))
    }
    pub fn model_copy(&self, len: usize, input: &[u8; CAP], output: &[u8; CAP]) -> Run<[u8; CAP]> {
        Ok(self
            .run(Role::Copy, len, FUEL)?
            .memory
            .output
            .map(|byte| byte.eval(input, output).unwrap()))
    }
}
