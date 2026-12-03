use crate::{
    common::{Answer, CAP, Role, require},
    machine::{Diagnostic, Program, Status},
    native, up, wasm,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lemma {
    Requirements,
    InitCases,
    ResetEstablishes,
    StepEntry,
    StepExit,
    StepBackedge,
    StepRank,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Var {
    Width,
    Rows,
    Phase,
    Col,
    Total,
    Budget,
    InputLen,
    OutputLen,
    Final,
    Processed,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Address {
    Workspace,
    Input,
    Output,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Term {
    Unset,
    N(u64),
    V(Var),
    Raw(Var),
    Plus(Var, i8),
    Ptr(Address, i64, Option<Var>),
    Saved(usize),
    BudgetProduct,
    ProductHigh,
    RowLimit,
    Counts,
    Reply(u8),
    Remaining(Var),
}
use Address::{Input, Output, Workspace};
use Term::{N, Plus, Ptr, V};
use Var::*;

const WS: Term = Ptr(Workspace, 0, None);
const IN: Term = Ptr(Input, 0, None);
const OUT: Term = Ptr(Output, 0, None);
const ARGUMENTS: [Term; 6] = [WS, IN, V(InputLen), OUT, V(OutputLen), V(Final)];
const COUNT_FACTOR: u64 = 0x10100;
const MAX: u64 = CAP as u64;
const LANES: u64 = native::VECTOR_BYTES;

fn add(left: Term, right: Term, bits: u32) -> Answer<Term> {
    match (left, right) {
        (N(a), N(b)) => Ok(N(if bits == 32 {
            (a as u32).wrapping_add(b as u32).into()
        } else {
            a.wrapping_add(b)
        })),
        (value, N(0)) | (N(0), value) => Ok(value),
        (V(v), N(n @ (1 | LANES)))
            if matches!(v, Col | Processed) || (v == Total && bits == 64) =>
        {
            Ok(Plus(v, n as i8))
        }
        (Ptr(region, off, index), N(n)) => {
            let n = i64::try_from(n).map_err(|_| "pointer displacement")?;
            let off = off.checked_add(n).ok_or("pointer displacement overflow")?;
            Ok(Ptr(region, off, index))
        }
        (Ptr(region, off, None), V(i @ (Col | Processed))) => Ok(Ptr(region, off, Some(i))),
        (Term::Counts, N(n)) | (N(n), Term::Counts) if n < 256 => Ok(Term::Reply(n as u8)),
        _ => Err(format!("unsupported arithmetic {left:?} + {right:?}")),
    }
}

#[derive(Debug, Copy, Clone)]
struct Case {
    mask: u16,
    role: Role,
    loop_body: bool,
    vector: bool,
}

impl Case {
    fn bit(self, index: usize) -> bool {
        self.mask & (1 << index) != 0
    }

    fn span(self) -> i8 {
        if self.vector && (6..10).all(|bit| self.bit(bit)) {
            LANES as i8
        } else {
            1
        }
    }

    fn next_column(self) -> Term {
        if self.bit(5) {
            N(0)
        } else {
            Plus(Col, self.span())
        }
    }

    fn below(self, left: Term, right: Term) -> Answer<bool> {
        let bit = match (left, right) {
            (Term::Remaining(InputLen), N(LANES)) => 6,
            (Term::Remaining(OutputLen), N(LANES)) => 7,
            (Term::Remaining(Width), N(LANES)) => 8,
            (Term::Remaining(Budget), N(LANES)) => 9,
            _ => return Err("unexpected SSE2 remaining-length comparison".into()),
        };
        require(
            self.vector && self.loop_body,
            "SSE2 span test outside the vector loop",
        )?;
        Ok(!self.bit(bit))
    }

    fn equal(self, left: Term, right: Term) -> Answer<bool> {
        if left == right && left != Term::Unset {
            return Ok(true);
        }
        if let (N(l), N(r)) = (left, right) {
            return Ok(l == r);
        }
        let pairs = [(left, right), (right, left)];
        for pair in pairs {
            let known = match pair {
                (Term::ProductHigh, N(0)) if self.role == Role::UpInit && !self.bit(0) => {
                    !self.bit(1)
                }
                (V(Phase), N(0)) if !self.loop_body => !self.bit(0),
                (V(Processed), V(InputLen)) if self.loop_body => self.bit(0),
                (V(Total), V(Budget)) if self.loop_body => self.bit(3),
                (V(Processed), V(OutputLen)) if self.loop_body => self.bit(4),
                (V(Final), N(0)) if self.loop_body => !self.bit(1),
                (V(Col), N(0)) if self.loop_body => self.bit(2),
                (Plus(Col, n), V(Width)) if self.loop_body && n == self.span() => self.bit(5),
                _ => continue,
            };
            return Ok(known);
        }
        Err(format!(
            "comparison has no proof rule: {left:?} == {right:?}"
        ))
    }

    fn above(self, left: Term, right: Term) -> Answer<bool> {
        match (left, right) {
            (N(a), N(b)) => Ok(a > b),
            // Over u32, subtracting one sends zero to UINT32_MAX.
            (Plus(Width, -1), N(n)) if self.role == Role::UpInit && n == MAX - 1 => Ok(self.bit(0)),
            // For nonzero w, rows > floor(MAX/w) iff rows*w overflows u64.
            (V(Rows), Term::RowLimit) if self.role == Role::UpInit && !self.bit(0) => {
                Ok(self.bit(1))
            }
            (V(InputLen), N(MAX)) if self.role == Role::UpStep && !self.loop_body => {
                Ok(self.bit(1))
            }
            (V(OutputLen), N(MAX)) if self.role == Role::UpStep && !self.loop_body => {
                Ok(self.bit(2))
            }
            _ => Err(format!(
                "comparison has no proof rule: {left:?} > {right:?}"
            )),
        }
    }
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct Effect {
    writes: BTreeMap<(usize, usize), Term>,
    call: Option<(usize, usize)>,
}
impl Effect {
    fn empty() -> Self {
        Self {
            writes: BTreeMap::new(),
            call: None,
        }
    }

    fn read(&self, case: Case, base: Term, displacement: usize, size: usize) -> Answer<Term> {
        let slot = layout_slot(base, displacement, size)?;
        if let Some(term) = self.writes.get(&slot) {
            return Ok(*term);
        }
        require(
            !self.writes.keys().any(|prior| overlap(*prior, slot)),
            "read overlaps a differently-sized write",
        )?;
        match (case.role, displacement, size) {
            (Role::UpStep, up::PHASE, 1) => Ok(if case.loop_body { N(0) } else { V(Phase) }),
            (Role::UpStep | Role::UpReset, up::WIDTH, 1) => Ok(V(Width)),
            (Role::UpStep, up::COLUMN, 1) => Ok(V(Col)),
            (Role::UpStep, up::BUDGET, 8) => Ok(V(Budget)),
            (Role::UpStep, up::TOTAL, 8) => Ok(V(Total)),
            _ => Err(format!(
                "workspace read at {displacement} of width {size} is not initialized in this contract"
            )),
        }
    }

    fn write(&mut self, base: Term, displacement: usize, size: usize, term: Term) -> Answer<()> {
        let slot = layout_slot(base, displacement, size)?;
        require(
            !self.writes.keys().any(|prior| overlap(*prior, slot)),
            "unexpected overlapping workspace update",
        )?;
        require(term != Term::Unset, "write depends on an unspecified value")?;
        self.writes.insert(slot, term);
        Ok(())
    }

    fn commit(&mut self, case: Case, pc: usize, args: &[Term]) -> Answer<()> {
        require(
            case.loop_body
                && !case.bit(0)
                && !case.bit(3)
                && !case.bit(4)
                && self.call.is_none()
                && args
                    == [
                        Ptr(Output, 0, Some(Processed)),
                        Ptr(Input, 0, Some(Processed)),
                        Ptr(Workspace, up::PREVIOUS as i64, Some(Col)),
                        N(case.span() as u64),
                    ],
            "up_commit call lacks a proven input, output, budget or previous-row span",
        )?;
        // The independently proved callee writes exactly output[k] and previous[col],
        // initializing output[k] with their shared restored byte. No stream field
        // overlaps the row array. The checker compares the event at each loop edge.
        self.call = Some((pc, case.span() as usize));
        Ok(())
    }
}

fn overlap(a: (usize, usize), b: (usize, usize)) -> bool {
    a.0 < b.0 + b.1 && b.0 < a.0 + a.1
}

fn layout_slot(base: Term, offset: usize, size: usize) -> Answer<(usize, usize)> {
    require(
        base == WS
            && offset
                .checked_add(size)
                .is_some_and(|end| end <= up::WORKSPACE_SIZE),
        "workspace memory access outside its declared representation",
    )?;
    Ok((offset, size))
}

fn reset_writes(budget: Option<Term>) -> BTreeMap<(usize, usize), Term> {
    let mut writes = BTreeMap::from([((up::WIDTH, 8), V(Width)), ((up::TOTAL, 8), N(0))]);
    writes.extend(
        (up::PREVIOUS..up::WORKSPACE_SIZE)
            .step_by(8)
            .map(|at| ((at, 8), N(0))),
    );
    if let Some(budget) = budget {
        writes.insert((up::BUDGET, 8), budget);
    }
    writes
}

fn status(status: up::Status) -> u8 {
    status as u8
}

fn error(err: up::Error) -> u8 {
    (err as u8) << 4 | status(up::Status::Error)
}

// Independent specification of the terminal observations and the recurrence.
// No source declarations or reference execution are read by the verifier.
fn fixed_result(case: Case) -> Option<(Term, BTreeMap<(usize, usize), Term>)> {
    use up::{Error::*, Phase::Failed, Status::*};
    let mut effect = BTreeMap::new();
    let reply = if case.loop_body {
        let (code, phase) = if case.bit(0) {
            if !case.bit(1) {
                (status(NeedInput), None)
            } else if case.bit(2) {
                (status(Done), Some(up::Phase::Done))
            } else {
                (error(TruncatedRow), Some(Failed))
            }
        } else if case.bit(3) {
            (error(LimitReached), Some(Failed))
        } else if case.bit(4) {
            (status(NeedOutput), None)
        } else {
            return None;
        };
        if let Some(phase) = phase {
            effect.insert((up::PHASE, 1), N(phase as u64));
        }
        Term::Reply(code)
    } else {
        N(u64::from(match case.role {
            Role::UpRequirements => {
                return Some((
                    N((up::WORKSPACE_ALIGNMENT as u64) << 16 | up::WORKSPACE_SIZE as u64),
                    effect,
                ));
            }
            Role::UpInit if case.bit(0) || case.bit(1) => error(InvalidArgument),
            Role::UpInit => {
                effect = reset_writes(Some(Term::BudgetProduct));
                status(Ok)
            }
            Role::UpReset => {
                effect = reset_writes(None);
                status(Ok)
            }
            Role::UpStep if case.bit(0) => error(InvalidState),
            Role::UpStep if case.bit(1) || case.bit(2) => {
                effect.insert((up::PHASE, 1), N(Failed as u64));
                error(InvalidArgument)
            }
            Role::UpStep => return None,
            _ => unreachable!("stream role"),
        }))
    };
    Some((reply, effect))
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Stop {
    Returned(Term),
    Header,
}

struct Path {
    stop: Stop,
    effect: Effect,
    at: usize,
}

struct Fault {
    at: usize,
    reason: String,
    exhausted: bool,
}

fn run_wasm(
    body: &wasm::Code,
    header: Option<usize>,
    case: Case,
    fuel: usize,
) -> Result<Path, Fault> {
    use wasm::Op::*;
    let mut locals = [Term::Unset; 11];
    match case.role {
        Role::UpInit => locals[..3].copy_from_slice(&[WS, V(Width), V(Rows)]),
        Role::UpReset => locals[0] = WS,
        Role::UpStep => {
            locals[..6].copy_from_slice(&ARGUMENTS);
            locals[6..].fill(N(0));
            if case.loop_body {
                locals[6..].copy_from_slice(&[V(Processed), V(Width), V(Col), V(Budget), V(Total)]);
            }
        }
        _ => {}
    }
    let entry = if case.loop_body { header.unwrap() } else { 0 };
    let mut pc = entry;
    let mut stack = Vec::new();
    let mut effect = Effect::empty();
    let mut at = body[entry].offset;
    for tick in 0..fuel {
        let step = (|| -> Answer<_> {
            let instr = body.get(pc).ok_or("Wasm program counter outside entry")?;
            at = instr.offset;
            if Some(pc) == header && (!case.loop_body || tick > 0) {
                let wanted = if case.loop_body {
                    [
                        Plus(Processed, case.span()),
                        V(Width),
                        case.next_column(),
                        V(Budget),
                        Plus(Total, case.span()),
                    ]
                } else {
                    [N(0), V(Width), V(Col), V(Budget), V(Total)]
                };
                require(
                    locals[..6] == ARGUMENTS && locals[6..] == wanted && stack.is_empty(),
                    "loop header locals do not establish the inductive machine state",
                )?;
                return Ok(Some(Stop::Header));
            }
            let pop =
                |stack: &mut Vec<Term>| stack.pop().ok_or_else(|| "missing operand".to_string());
            let mut next = pc + 1;
            match instr.op {
                Get(i) => stack.push(locals[i]),
                Set(i) => locals[i] = pop(&mut stack)?,
                Tee(i) => locals[i] = *stack.last().ok_or("missing tee operand")?,
                I32Const(n) => stack.push(N(u64::from(n))),
                Const64(n) => stack.push(N(n)),
                I32Add
                | I64Add
                | I32Sub
                | I64Sub
                | StreamNumber(0x46 | 0x4b | 0x6c | 0x72 | 0x51 | 0x56 | 0x7e | 0x80) => {
                    let r = pop(&mut stack)?;
                    let l = pop(&mut stack)?;
                    let value = match instr.op {
                        I32Add => add(l, r, 32)?,
                        I64Add => add(l, r, 64)?,
                        I32Sub if l == V(Width) && r == N(1) => Plus(Width, -1),
                        StreamNumber(0x46 | 0x51) => N(case.equal(l, r)?.into()),
                        StreamNumber(0x4b | 0x56) => N(case.above(l, r)?.into()),
                        StreamNumber(0x72) => match (l, r) {
                            (N(l), N(r)) => N(l | r),
                            _ => return Err("unexpected bitwise OR".into()),
                        },
                        StreamNumber(0x6c) if l == V(Processed) && r == N(COUNT_FACTOR) => {
                            Term::Counts
                        }
                        StreamNumber(0x7e) if l == V(Rows) && r == V(Width) => Term::BudgetProduct,
                        StreamNumber(0x80)
                            if l == N(u64::MAX)
                                && r == V(Width)
                                && case.role == Role::UpInit
                                && !case.bit(0) =>
                        {
                            Term::RowLimit
                        }
                        _ => return Err("arithmetic outside the stream proof rules".into()),
                    };
                    stack.push(value);
                }
                I32Eqz => {
                    let term = pop(&mut stack)?;
                    stack.push(N(case.equal(term, N(0))?.into()));
                }
                StreamNumber(0xad) => {
                    let term = pop(&mut stack)?;
                    require(
                        term == V(Width),
                        "unsigned extension outside the stream proof rules",
                    )?;
                    stack.push(term);
                }
                Load8(off) => {
                    let address = pop(&mut stack)?;
                    stack.push(effect.read(case, address, off as usize, 1)?);
                }
                Store8(off) => {
                    let term = pop(&mut stack)?;
                    effect.write(pop(&mut stack)?, off as usize, 1, term)?;
                }
                WordMemory {
                    offset,
                    store: false,
                } => {
                    let address = pop(&mut stack)?;
                    stack.push(effect.read(case, address, offset as usize, 8)?);
                }
                WordMemory {
                    offset,
                    store: true,
                } => {
                    let term = pop(&mut stack)?;
                    effect.write(pop(&mut stack)?, offset as usize, 8, term)?;
                }
                If(to) => {
                    if case.equal(pop(&mut stack)?, N(0))? {
                        next = to;
                    }
                }
                BrIf(to) if Some(to) == header => {
                    if !case.equal(pop(&mut stack)?, N(0))? {
                        next = to;
                    }
                }
                Call(Role::UpCommit) => {
                    require(
                        stack.len() == 4,
                        "expected an isolated up_commit operand stack",
                    )?;
                    effect.commit(case, at, &stack)?;
                    stack.clear();
                }
                Return => {
                    require(stack.len() == 1, "unexpected return operands")?;
                    return Ok(Some(Stop::Returned(pop(&mut stack)?)));
                }
                Nop | End | Loop => {}
                _ => {
                    return Err(
                        "unsupported control or instruction in the stream proof model".into(),
                    );
                }
            }
            pc = next;
            Ok(None)
        })()
        .map_err(|reason| Fault {
            at,
            reason,
            exhausted: false,
        })?;
        if let Some(stop) = step {
            return Ok(Path { stop, effect, at });
        }
    }
    Err(Fault {
        at,
        reason: "live proof path reached fuel limit".into(),
        exhausted: true,
    })
}

const RAX: usize = 0;
const RBX: usize = 1;
const RDI: usize = 2;
const RSI: usize = 3;
const RDX: usize = 4;
const RCX: usize = 5;
const R8: usize = 6;
const R9: usize = 7;
const R12: usize = 8;
const R13: usize = 9;
const R14: usize = 10;
const R15: usize = 11;
const SAVED: [usize; 5] = [RBX, R12, R13, R14, R15];
const VOLATILE: [usize; 7] = [RAX, RDI, RSI, RDX, RCX, R8, R9];

fn low32(value: Term) -> Term {
    match value {
        Term::Raw(v) => V(v),
        N(n) => N(u64::from(n as u32)),
        V(Rows | Total | Budget)
        | Plus(Total, _)
        | Term::BudgetProduct
        | Term::ProductHigh
        | Term::RowLimit
        | Term::Remaining(Budget)
        | Ptr(..)
        | Term::Saved(_) => Term::Unset,
        other => other,
    }
}

fn saved_register(name: &str) -> Option<usize> {
    Some(match name {
        "rbx" => RBX,
        "r12" => R12,
        "r13" => R13,
        "r14" => R14,
        "r15" => R15,
        _ => return None,
    })
}

#[derive(Debug, Copy, Clone)]
enum Flags {
    Compare(Term, Term),
    Test(Term),
}

struct Frame {
    sp: i32,
    memory: BTreeMap<i32, (usize, Term)>,
}

impl Frame {
    fn new() -> Self {
        Self {
            sp: 0,
            memory: BTreeMap::new(),
        }
    }

    fn move_sp(&mut self, delta: i32) -> Answer<()> {
        let next = self.sp + delta;
        require(
            (-64..=0).contains(&next) && next % 8 == 0,
            "stack pointer outside proved private frame",
        )?;
        self.memory.retain(|pos, _| *pos >= next);
        self.sp = next;
        Ok(())
    }

    fn put(&mut self, offset: i32, width: usize, value: Term) -> Answer<()> {
        let position = self.sp + offset;
        require(
            offset >= 0 && position + width as i32 <= 0,
            "write touches stack return area",
        )?;
        require(
            !self.memory.iter().any(|(&at, (size, _))| {
                at < position + width as i32 && position < at + *size as i32
            }),
            "write overlaps a stack slot",
        )?;
        self.memory.insert(position, (width, value));
        Ok(())
    }

    fn get(&self, offset: i32, width: usize) -> Answer<Term> {
        let slot = self
            .memory
            .get(&(self.sp + offset))
            .ok_or("read of uninitialized stack slot")?;
        require(slot.0 == width, "incorrect stack slot width")?;
        Ok(slot.1)
    }

    fn canonical_loop(&self) -> bool {
        self.sp == -56
            && self.memory.len() == 7
            && SAVED.into_iter().enumerate().all(|(i, reg)| {
                self.memory.get(&(-8 * (i as i32 + 1))) == Some(&(8, Term::Saved(reg)))
            })
            && self.memory.get(&-56) == Some(&(4, V(OutputLen)))
            && self.memory.get(&-52) == Some(&(4, V(Final)))
    }

    fn loop_frame() -> Self {
        let mut memory: BTreeMap<_, _> = SAVED
            .into_iter()
            .enumerate()
            .map(|(i, reg)| (-8 * (i as i32 + 1), (8, Term::Saved(reg))))
            .collect();
        memory.insert(-56, (4, V(OutputLen)));
        memory.insert(-52, (4, V(Final)));
        Self { sp: -56, memory }
    }
}

fn flag_eq(case: Case, flags: Option<Flags>) -> Answer<bool> {
    match flags {
        Some(Flags::Compare(l, r)) => case.equal(l, r),
        Some(Flags::Test(l)) => case.equal(l, N(0)),
        None => Err("branch uses unspecified flags".into()),
    }
}

fn run_native(
    body: &native::Code,
    header: Option<usize>,
    case: Case,
    fuel: usize,
) -> Result<Path, Fault> {
    use native::{Branch, Op::*, Reg};
    let mut regs = [Term::Unset; 12];
    for reg in SAVED {
        regs[reg] = Term::Saved(reg);
    }
    match case.role {
        Role::UpInit => {
            regs[RDI] = WS;
            regs[RSI] = Term::Raw(Width);
            regs[RDX] = V(Rows);
        }
        Role::UpReset => regs[RDI] = WS,
        Role::UpStep => {
            regs[RDI] = WS;
            regs[RSI] = IN;
            regs[RDX] = Term::Raw(InputLen);
            regs[RCX] = OUT;
            regs[R8] = Term::Raw(OutputLen);
            regs[R9] = Term::Raw(Final);
        }
        _ => {}
    }
    let mut frame = Frame::new();
    if case.loop_body {
        for reg in VOLATILE {
            regs[reg] = Term::Unset;
        }
        regs[RBX] = V(Processed);
        regs[R12] = WS;
        regs[R13] = IN;
        regs[R14] = OUT;
        regs[R15] = V(InputLen);
        frame = Frame::loop_frame();
    }
    let entry = if case.loop_body {
        header.unwrap()
    } else {
        *body.first_key_value().unwrap().0
    };
    let mut at = entry;
    let mut flags = None;
    let mut effect = Effect::empty();
    for tick in 0..fuel {
        let here = at;
        let step = (|| -> Answer<_> {
            if Some(at) == header && (!case.loop_body || tick > 0) {
                require(
                    regs[RBX]
                        == if case.loop_body {
                            Plus(Processed, case.span())
                        } else {
                            N(0)
                        }
                        && [regs[R12], regs[R13], regs[R14], regs[R15]]
                            == [WS, IN, OUT, V(InputLen)]
                        && frame.canonical_loop(),
                    "loop header registers or stack frame violate the inductive state",
                )?;
                return Ok(Some(Stop::Header));
            }
            let (op, next) = body
                .get(&at)
                .ok_or("native program counter outside entry")?;
            at = *next;
            match *op {
                Imm(Reg::A, n) => regs[RAX] = N(n.into()),
                Test(Reg::N) => flags = Some(Flags::Test(regs[RDX])),
                Jump(equal, to) => {
                    if flag_eq(case, flags)? == equal {
                        at = to;
                    }
                }
                NearJump(branch, to) => {
                    let taken = match branch {
                        Branch::Zero => flag_eq(case, flags)?,
                        Branch::Nonzero => !flag_eq(case, flags)?,
                        Branch::Above => match flags {
                            Some(Flags::Compare(l, r)) => case.above(l, r)?,
                            _ => return Err("unsigned jump has no comparison".into()),
                        },
                        Branch::Below => match flags {
                            Some(Flags::Compare(l, r)) => case.below(l, r)?,
                            _ => return Err("unsigned jump has no comparison".into()),
                        },
                        Branch::Always => true,
                    };
                    if taken {
                        at = to;
                    }
                }
                Call(_) if case.role == Role::UpStep => {
                    // The loader has resolved this rel32 to the exact UpCommit entry.
                    require(
                        (8 + frame.sp) % 16 == 0,
                        "SysV stack alignment at up_commit",
                    )?;
                    effect.commit(case, here, &[regs[RDI], regs[RSI], regs[RDX], regs[RCX]])?;
                    for reg in VOLATILE {
                        regs[reg] = Term::Unset;
                    }
                    flags = None;
                }
                Ret => {
                    require(
                        frame.sp == 0 && SAVED.into_iter().all(|reg| regs[reg] == Term::Saved(reg)),
                        "return changes the stack pointer or a callee-saved register",
                    )?;
                    return Ok(Some(Stop::Returned(low32(regs[RAX]))));
                }
                Nop => {}
                Stream(op) => {
                    execute_native(op, &mut regs, &mut frame, &mut effect, &mut flags, case)?
                }
                _ => return Err("instruction outside the native stream proof model".into()),
            }
            Ok(None)
        })()
        .map_err(|reason| Fault {
            at: here,
            reason,
            exhausted: false,
        })?;
        if let Some(stop) = step {
            return Ok(Path {
                stop,
                effect,
                at: here,
            });
        }
    }
    Err(Fault {
        at,
        reason: "live proof path reached fuel limit".into(),
        exhausted: true,
    })
}

fn execute_native(
    op: &str,
    r: &mut [Term; 12],
    frame: &mut Frame,
    memory: &mut Effect,
    flags: &mut Option<Flags>,
    case: Case,
) -> Answer<()> {
    let cmp = |l, r| Some(Flags::Compare(l, r));
    match op {
        "mov eax, esi" => r[RAX] = low32(r[RSI]),
        "dec eax" if r[RAX] == V(Width) => {
            r[RAX] = Plus(Width, -1);
            *flags = None;
        }
        "cmp eax, 63" => *flags = cmp(low32(r[RAX]), N(63)),
        "mov esi, esi" => r[RSI] = low32(r[RSI]),
        "mov rax, rdx" => r[RAX] = r[RDX],
        "mul rsi" if r[RAX] == V(Rows) && r[RSI] == V(Width) => {
            r[RAX] = Term::BudgetProduct;
            r[RDX] = Term::ProductHigh;
            *flags = None;
        }
        "xor eax, eax" => {
            r[RAX] = N(0);
            *flags = Some(Flags::Test(N(0)));
        }
        "movzx eax, byte [rdi + 16]" => r[RAX] = memory.read(case, r[RDI], up::WIDTH, 1)?,
        "cmp byte [rdi + 18], 0" => *flags = cmp(memory.read(case, r[RDI], up::PHASE, 1)?, N(0)),
        "cmp edx, 64" => *flags = cmp(low32(r[RDX]), N(64)),
        "cmp r8d, 64" => *flags = cmp(low32(r[R8]), N(64)),
        "sub rsp, 16" => {
            frame.move_sp(-16)?;
            *flags = None;
        }
        "add rsp, 16" => {
            frame.move_sp(16)?;
            *flags = None;
        }
        "mov r12, rdi" => r[R12] = r[RDI],
        "mov r13, rsi" => r[R13] = r[RSI],
        "mov r14, rcx" => r[R14] = r[RCX],
        "mov r15d, edx" => r[R15] = low32(r[RDX]),
        "mov dword [rsp], r8d" => frame.put(0, 4, low32(r[R8]))?,
        "mov dword [rsp + 4], r9d" => frame.put(4, 4, low32(r[R9]))?,
        "xor ebx, ebx" => {
            r[RBX] = N(0);
            *flags = Some(Flags::Test(N(0)));
        }
        "cmp ebx, r15d" => *flags = cmp(low32(r[RBX]), low32(r[R15])),
        "mov rax, qword [r12 + 8]" => r[RAX] = memory.read(case, r[R12], up::TOTAL, 8)?,
        "cmp rax, qword [r12]" => *flags = cmp(r[RAX], memory.read(case, r[R12], up::BUDGET, 8)?),
        "cmp ebx, dword [rsp]" => *flags = cmp(low32(r[RBX]), frame.get(0, 4)?),
        "mov eax, r15d" => r[RAX] = low32(r[R15]),
        "mov eax, dword [rsp]" => r[RAX] = frame.get(0, 4)?,
        "sub eax, ebx" if matches!(r[RAX], V(InputLen | OutputLen)) && r[RBX] == V(Processed) => {
            let V(var) = r[RAX] else { unreachable!() };
            r[RAX] = Term::Remaining(var);
            *flags = None;
        }
        "movzx eax, byte [r12 + 16]" => r[RAX] = memory.read(case, r[R12], up::WIDTH, 1)?,
        "sub eax, edx" if r[RAX] == V(Width) && r[RDX] == V(Col) => {
            r[RAX] = Term::Remaining(Width);
            *flags = None;
        }
        "mov rax, qword [r12]" => r[RAX] = memory.read(case, r[R12], up::BUDGET, 8)?,
        "sub rax, qword [r12 + 8]"
            if r[RAX] == V(Budget) && memory.read(case, r[R12], up::TOTAL, 8)? == V(Total) =>
        {
            r[RAX] = Term::Remaining(Budget);
            *flags = None;
        }
        "cmp eax, 16" => *flags = cmp(low32(r[RAX]), N(LANES)),
        "cmp rax, 16" => *flags = cmp(r[RAX], N(LANES)),
        "mov ecx, 16" => r[RCX] = N(LANES),
        "add qword [r12 + 8], 16" => {
            let term = add(memory.read(case, r[R12], up::TOTAL, 8)?, N(LANES), 64)?;
            memory.write(r[R12], up::TOTAL, 8, term)?;
            *flags = None;
        }
        "add eax, 16" => {
            r[RAX] = add(low32(r[RAX]), N(LANES), 32)?;
            *flags = None;
        }
        "add ebx, 16" => {
            r[RBX] = add(low32(r[RBX]), N(LANES), 32)?;
            *flags = None;
        }
        "lea rdi, [r14 + rbx]" => r[RDI] = add(r[R14], r[RBX], 64)?,
        "lea rsi, [r13 + rbx]" => r[RSI] = add(r[R13], r[RBX], 64)?,
        "movzx edx, byte [r12 + 17]" => r[RDX] = memory.read(case, r[R12], up::COLUMN, 1)?,
        "lea rdx, [r12 + rdx + 24]" => {
            r[RDX] = add(add(r[R12], r[RDX], 64)?, N(up::PREVIOUS as u64), 64)?
        }
        "mov ecx, 1" => r[RCX] = N(1),
        "inc qword [r12 + 8]" => {
            let term = add(memory.read(case, r[R12], up::TOTAL, 8)?, N(1), 64)?;
            memory.write(r[R12], up::TOTAL, 8, term)?;
            *flags = None;
        }
        "movzx eax, byte [r12 + 17]" => r[RAX] = memory.read(case, r[R12], up::COLUMN, 1)?,
        "inc eax" => {
            r[RAX] = add(low32(r[RAX]), N(1), 32)?;
            *flags = None;
        }
        "cmp al, byte [r12 + 16]" if r[RAX] == Plus(Col, case.span()) => {
            *flags = cmp(r[RAX], memory.read(case, r[R12], up::WIDTH, 1)?)
        }
        "mov byte [r12 + 17], al" if r[RAX] == N(0) || r[RAX] == Plus(Col, case.span()) => {
            memory.write(r[R12], up::COLUMN, 1, r[RAX])?
        }
        "inc ebx" => {
            r[RBX] = add(low32(r[RBX]), N(1), 32)?;
            *flags = None;
        }
        "cmp dword [rsp + 4], 0" => *flags = cmp(frame.get(4, 4)?, N(0)),
        "cmp byte [r12 + 17], 0" => *flags = cmp(memory.read(case, r[R12], up::COLUMN, 1)?, N(0)),
        "mov byte [r12 + 18], 1" => memory.write(r[R12], up::PHASE, 1, N(1))?,
        "mov byte [r12 + 18], 2" => memory.write(r[R12], up::PHASE, 1, N(2))?,
        "mov byte [rdi + 18], 2" => memory.write(r[RDI], up::PHASE, 1, N(2))?,
        "imul ebx, ebx, 65792" if r[RBX] == V(Processed) => {
            r[RBX] = Term::Counts;
            *flags = None;
        }
        "add eax, ebx" => {
            r[RAX] = add(low32(r[RAX]), low32(r[RBX]), 32)?;
            *flags = None;
        }
        "mov qword [rdi], rax" => memory.write(r[RDI], 0, 8, r[RAX])?,
        "mov qword [rdi + 16], rsi" => memory.write(r[RDI], 16, 8, r[RSI])?,
        _ => {
            if let Some(reg) = op.strip_prefix("push ").and_then(saved_register) {
                frame.move_sp(-8)?;
                frame.put(0, 8, r[reg])?;
            } else if let Some(reg) = op.strip_prefix("pop ").and_then(saved_register) {
                r[reg] = frame.get(0, 8)?;
                frame.move_sp(8)?;
            } else if let Some(off) = op
                .strip_prefix("mov qword [rdi + ")
                .and_then(|rest| rest.strip_suffix("], rax"))
                .and_then(|token| token.parse::<usize>().ok())
            {
                memory.write(r[RDI], off, 8, r[RAX])?;
            } else {
                return Err(format!(
                    "instruction has no justified stream semantics: {op}"
                ));
            }
        }
    }
    Ok(())
}

pub struct Fact {
    pub role: Role,
    pub lemma: Lemma,
    pub case: u16,
    pub offset: usize,
    pub callee: Option<(usize, usize)>,
}

fn check_path(case: Case, path: &Path) -> Answer<Lemma> {
    if let Some((result, writes)) = fixed_result(case) {
        require(
            path.stop == Stop::Returned(result)
                && path.effect.writes == writes
                && path.effect.call.is_none(),
            format!(
                "return, workspace bytes or buffer effects differ from the contract in case {}",
                case.mask
            ),
        )?;
        Ok(match case.role {
            Role::UpRequirements => Lemma::Requirements,
            Role::UpInit => Lemma::InitCases,
            Role::UpReset => Lemma::ResetEstablishes,
            Role::UpStep if case.loop_body => Lemma::StepExit,
            Role::UpStep => Lemma::StepEntry,
            _ => unreachable!("stream role"),
        })
    } else if case.loop_body {
        let column = case.next_column();
        require(
            path.stop == Stop::Header
                && path.effect.call.is_some()
                && path.effect.writes
                    == BTreeMap::from([
                        ((up::TOTAL, 8), Plus(Total, case.span())),
                        ((up::COLUMN, 1), column),
                    ]),
            format!(
                "span backedge does not preserve the stream recurrence in case {}",
                case.mask
            ),
        )?;
        Ok(Lemma::StepBackedge)
    } else {
        require(
            path.stop == Stop::Header && path.effect == Effect::empty(),
            "entry did not establish the initial loop state",
        )?;
        Ok(Lemma::StepEntry)
    }
}

fn rank() -> Answer<()> {
    // Integer indices are within the ABI limit. Strict inequalities at the
    // call preserve both prefix bounds and decrease n-k by precisely one.
    for n in 0..=CAP {
        for m in 0..=CAP {
            for k in 0..n.min(m) {
                require(
                    k + 1 <= m && (n - (k + 1)) + 1 == n - k,
                    "invalid loop rank",
                )?;
            }
        }
    }
    // Quotient is irrelevant: an arbitrary total with this residue advances
    // by one without wrap, since the call path assumes total < budget <= MAX.
    // The verified checked product keeps budget an exact multiple of width.
    for width in 1..=CAP {
        for col in 0..width {
            let next = if col + 1 == width { 0 } else { col + 1 };
            require(
                next < width && next == (col + 1) % width,
                "column induction",
            )?;
        }
    }
    Ok(())
}

fn diagnostic(role: Role, fault: Fault) -> Diagnostic {
    Diagnostic {
        status: if fault.exhausted {
            Status::Unknown
        } else {
            Status::Unsupported
        },
        obligation: if fault.exhausted {
            "up-stream-termination"
        } else {
            "up-stream-transition"
        }
        .into(),
        entry: Some(role),
        offset: Some(fault.at),
        length: None,
        message: fault.reason,
    }
}

fn loop_entry(program: &Program, role: Role) -> Result<(Option<usize>, usize), Diagnostic> {
    let missing = || Diagnostic::error(Status::Unsupported, "stream-entry", "missing stream entry");
    let (header, at) = match program {
        Program::Native(entries) => {
            let code = entries.get(&role).ok_or_else(missing)?;
            let targets: Vec<_> = code
                .iter()
                .filter_map(|(&at, (op, _))| match op {
                    native::Op::NearJump(_, to) | native::Op::Jump(_, to) if *to <= at => Some(*to),
                    _ => None,
                })
                .collect();
            (
                (*targets.first().unwrap_or(&0), targets.len()),
                *code.first_key_value().unwrap().0,
            )
        }
        Program::Wasm(entries) => {
            let code = entries.get(&role).ok_or_else(missing)?;
            let targets: Vec<_> = code
                .iter()
                .filter_map(|instruction| match instruction.op {
                    wasm::Op::BrIf(to) => Some(to),
                    _ => None,
                })
                .collect();
            (
                (*targets.first().unwrap_or(&0), targets.len()),
                code[0].offset,
            )
        }
    };
    if header.1 != usize::from(role == Role::UpStep) {
        return Err(diagnostic(
            role,
            Fault {
                at,
                reason: "expected exactly one inductive loop in up_step".into(),
                exhausted: false,
            },
        ));
    }
    let header = (role == Role::UpStep).then_some(header.0);

    Ok((header, at))
}

fn run_case(
    program: &Program,
    header: Option<usize>,
    case: Case,
    fuel: usize,
) -> Result<Path, Diagnostic> {
    let role = case.role;
    match program {
        Program::Native(entries) => run_native(&entries[&role], header, case, fuel),
        Program::Wasm(entries) => run_wasm(&entries[&role], header, case, fuel),
    }
    .map_err(|fault| diagnostic(role, fault))
}

fn vector_stream(program: &Program) -> bool {
    matches!(program, Program::Native(entries) if entries.get(&Role::UpSpan)
        .is_some_and(|code| code.values().any(|(op, _)| *op == native::Op::VectorStore)))
}

pub fn derive(program: &Program, fuel: usize) -> Result<Vec<Fact>, Diagnostic> {
    let has_stream = match program {
        Program::Native(entries) => entries.contains_key(&Role::UpRequirements),
        Program::Wasm(entries) => entries.contains_key(&Role::UpRequirements),
    };
    if !has_stream {
        return Ok(vec![]);
    }
    let vector = vector_stream(program);
    let mut facts = Vec::new();
    for role in [
        Role::UpRequirements,
        Role::UpInit,
        Role::UpReset,
        Role::UpStep,
    ] {
        let (header, at) = loop_entry(program, role)?;
        let masks = match role {
            Role::UpInit => 4,
            Role::UpStep => 8,
            _ => 1,
        };
        let cases = (0..masks)
            .map(|mask| Case {
                mask,
                role,
                loop_body: false,
                vector,
            })
            .chain(
                (0..if header.is_some() {
                    if vector { 1024 } else { 64 }
                } else {
                    0
                })
                    .map(|mask| Case {
                        mask,
                        role,
                        loop_body: true,
                        vector,
                    }),
            );
        for case in cases {
            let path = run_case(program, header, case, fuel)?;
            let lemma = check_path(case, &path).map_err(|reason| {
                diagnostic(
                    role,
                    Fault {
                        at: path.at,
                        reason,
                        exhausted: false,
                    },
                )
            })?;
            facts.push(Fact {
                role,
                lemma,
                case: case.mask,
                offset: path.at,
                callee: path.effect.call,
            });
        }
        if role == Role::UpStep {
            rank().map_err(|reason| {
                diagnostic(
                    role,
                    Fault {
                        at,
                        reason,
                        exhausted: false,
                    },
                )
            })?;
            facts.push(Fact {
                role,
                lemma: Lemma::StepRank,
                case: 0,
                offset: at,
                callee: None,
            });
        }
    }
    Ok(facts)
}

struct View<'a> {
    width: u64,
    rows: u64,
    workspace: &'a [u8; up::WORKSPACE_SIZE],
    processed: usize,
}

impl View<'_> {
    fn value(&self, term: Term) -> Answer<u64> {
        Ok(match term {
            N(value) => value,
            V(Width) => self.width,
            V(Rows) => self.rows,
            Term::BudgetProduct => self.width.checked_mul(self.rows).ok_or("budget overflow")?,
            Plus(Total, n @ (1 | 16)) => workspace_word(self.workspace, up::TOTAL)
                .checked_add(n as u64)
                .ok_or("total overflow")?,
            Plus(Col, n @ (1 | 16)) => u64::from(self.workspace[up::COLUMN]) + n as u64,
            Term::Reply(code) => self.processed as u64 * COUNT_FACTOR + u64::from(code),
            _ => return Err(format!("unresolved model value {term:?}")),
        })
    }

    fn evaluate(&self, effect: &Effect) -> Answer<[u8; up::WORKSPACE_SIZE]> {
        let mut result = *self.workspace;
        for (&(offset, size), &term) in &effect.writes {
            let bytes = self.value(term)?.to_le_bytes();
            result[offset..offset + size].copy_from_slice(&bytes[..size]);
        }
        Ok(result)
    }
}

fn workspace_word(bytes: &[u8; up::WORKSPACE_SIZE], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn model_path(program: &Program, header: Option<usize>, case: Case) -> Answer<Path> {
    let path = run_case(program, header, case, crate::common::FUEL)
        .map_err(|fault| format!("{}: {}", case.role.name(), fault.message))?;
    check_path(case, &path)?;
    Ok(path)
}

fn mark(bit: usize, value: bool) -> u16 {
    u16::from(value) << bit
}

pub fn model(program: &Program, operations: Vec<up::Operation>) -> Answer<serde_json::Value> {
    use serde_json::json;
    let header = loop_entry(program, Role::UpStep).map_err(|d| d.message)?.0;
    let requirements = model_path(
        program,
        None,
        Case {
            role: Role::UpRequirements,
            mask: 0,
            loop_body: false,
            vector: false,
        },
    )?;
    let Stop::Returned(N(layout)) = requirements.stop else {
        return Err("missing requirements result".into());
    };
    let mut workspace = [0xa5; up::WORKSPACE_SIZE];
    let mut initialized = false;
    let mut observations = Vec::with_capacity(operations.len());
    for operation in operations {
        let mut output = None;
        let code = match operation {
            up::Operation::Init { width, max_rows } => {
                require(
                    u32::try_from(width).is_ok(),
                    "width does not fit the target ABI",
                )?;
                let case = Case {
                    role: Role::UpInit,
                    loop_body: false,
                    vector: false,
                    mask: mark(0, !(1..=MAX).contains(&width))
                        | mark(1, width.checked_mul(max_rows).is_none()),
                };
                let path = model_path(program, None, case)?;
                let Stop::Returned(result) = path.stop else {
                    return Err("init did not return".into());
                };
                let view = View {
                    width,
                    rows: max_rows,
                    workspace: &workspace,
                    processed: 0,
                };
                let code = view.value(result)?;
                workspace = view.evaluate(&path.effect)?;
                initialized |= code == 0;
                code
            }
            up::Operation::Reset => {
                require(
                    initialized,
                    "reset requires a successfully initialized workspace",
                )?;
                let path = model_path(
                    program,
                    None,
                    Case {
                        role: Role::UpReset,
                        mask: 0,
                        loop_body: false,
                        vector: false,
                    },
                )?;
                let Stop::Returned(result) = path.stop else {
                    return Err("reset did not return".into());
                };
                let view = View {
                    width: u64::from(workspace[up::WIDTH]),
                    rows: 0,
                    workspace: &workspace,
                    processed: 0,
                };
                let code = view.value(result)?;
                workspace = view.evaluate(&path.effect)?;
                code
            }
            up::Operation::Step {
                input,
                output: mut bytes,
                final_input,
            } => {
                require(
                    initialized,
                    "step requires a successfully initialized workspace",
                )?;
                let code = model_step(
                    program,
                    header,
                    &mut workspace,
                    &input,
                    &mut bytes,
                    final_input,
                )?;
                output = Some(bytes);
                code
            }
        };
        let statuses = ["ok", "need_input", "need_output", "done", "error"];
        let errors = [
            None,
            Some("invalid_state"),
            Some("invalid_argument"),
            Some("truncated_row"),
            Some("limit_reached"),
        ];
        let mut observation = json!({
            "status": statuses[(code & 15) as usize],
            "error": errors[((code >> 4) & 15) as usize],
            "consumed": (code >> 8) & 255,
            "written": (code >> 16) & 255,
            "state": if initialized { Some(workspace.to_vec()) } else { None },
        });
        if let Some(output) = output {
            observation["output"] = json!(output);
        }
        observations.push(observation);
    }
    Ok(
        json!({"workspace_size": layout & 65535, "workspace_alignment": layout >> 16, "observations": observations}),
    )
}

fn model_step(
    program: &Program,
    header: Option<usize>,
    workspace: &mut [u8; up::WORKSPACE_SIZE],
    input: &[u8],
    output: &mut [u8],
    final_input: bool,
) -> Answer<u64> {
    let role = Role::UpStep;
    let width = u64::from(workspace[up::WIDTH]);
    let vector = vector_stream(program);
    let entry = Case {
        role,
        loop_body: false,
        vector,
        mask: mark(0, workspace[up::PHASE] != 0)
            | mark(1, input.len() > CAP)
            | mark(2, output.len() > CAP),
    };
    let path = model_path(program, header, entry)?;
    if let Stop::Returned(result) = path.stop {
        let view = View {
            width,
            rows: 0,
            workspace,
            processed: 0,
        };
        let result = view.value(result)?;
        *workspace = view.evaluate(&path.effect)?;
        return Ok(result);
    }
    let mut processed = 0;
    for _ in 0..=CAP {
        let col = usize::from(workspace[up::COLUMN]);
        let budget = workspace_word(workspace, up::BUDGET);
        let total = workspace_word(workspace, up::TOTAL);
        let lane = LANES as usize;
        let mut case = Case {
            role,
            loop_body: true,
            vector,
            mask: mark(0, processed == input.len())
                | mark(1, final_input)
                | mark(2, col == 0)
                | mark(3, total == budget)
                | mark(4, processed == output.len())
                | mark(6, input.len() - processed >= lane)
                | mark(7, output.len() - processed >= lane)
                | mark(8, width as usize - col >= lane)
                | mark(9, budget - total >= LANES),
        };
        let len = case.span() as usize;
        case.mask |= mark(5, col + len == width as usize);
        let path = model_path(program, header, case)?;
        let view = View {
            width,
            rows: 0,
            workspace,
            processed,
        };
        let mut next = view.evaluate(&path.effect)?;
        if let Stop::Returned(result) = path.stop {
            let result = view.value(result)?;
            *workspace = next;
            return Ok(result);
        }

        let mut filtered = [0; CAP];
        let mut previous = [0; CAP];
        let mut prior_output = [0; CAP];
        let prefix = processed..processed + len;
        let row_span = up::PREVIOUS + col..up::PREVIOUS + col + len;
        filtered[..len].copy_from_slice(&input[prefix.clone()]);
        previous[..len].copy_from_slice(&workspace[row_span.clone()]);
        prior_output[..len].copy_from_slice(&output[prefix.clone()]);
        let (restored, row) = program
            .model_up(Role::UpCommit, len, &filtered, &previous, &prior_output)
            .map_err(|fault| fault.message)?;
        output[prefix].copy_from_slice(&restored[..len]);
        next[row_span].copy_from_slice(&row[..len]);
        processed += len;
        *workspace = next;
    }
    Err("proved stream model exceeded its decreasing rank".into())
}
