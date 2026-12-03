use crate::{
    common::*,
    metrics::{BuildTiming, Span},
    source::{self, Line, Package},
};
use std::collections::BTreeMap;

const MAGIC: &[u8] = b"\0asm\x01\0\0\0";
const TYPES: &[u8] = b"\x02\x60\x02\x7e\x7e\x01\x7e\x60\x03\x7f\x7f\x7f\x00";
const FUNCTIONS: &[u8] = b"\x02\x00\x01";
const MEMORY: &[u8] = b"\x01\x01\x01\x01";
const EXPORTS: &[u8] = b"\x03\x03add\x00\x00\x04copy\x00\x01\x06memory\x02\x00";

fn profile(stage: Stage) -> [&'static [u8]; 4] {
    match stage {
        Stage::P0 => [TYPES, FUNCTIONS, MEMORY, EXPORTS],
        Stage::P1 | Stage::P2Parts => [
            b"\x03\x60\x02\x7e\x7e\x01\x7e\x60\x03\x7f\x7f\x7f\x00\x60\x04\x7f\x7f\x7f\x7f\x00",
            b"\x04\x00\x01\x02\x02",
            MEMORY,
            b"\x05\x03add\x00\x00\x04copy\x00\x01\x06memory\x02\x00\x07up_span\x00\x02\x09up_commit\x00\x03",
        ],
        Stage::P1Stream | Stage::P2Stream => [
            b"\x07\
              \x60\x02\x7e\x7e\x01\x7e\
              \x60\x03\x7f\x7f\x7f\x00\
              \x60\x04\x7f\x7f\x7f\x7f\x00\
              \x60\x00\x01\x7f\
              \x60\x03\x7f\x7f\x7e\x01\x7f\
              \x60\x06\x7f\x7f\x7f\x7f\x7f\x7f\x01\x7f\
              \x60\x01\x7f\x01\x7f",
            b"\x08\x00\x01\x02\x02\x03\x04\x05\x06",
            MEMORY,
            b"\x09\x03add\x00\x00\x04copy\x00\x01\x06memory\x02\x00\
              \x07up_span\x00\x02\x09up_commit\x00\x03\
              \x0fup_requirements\x00\x04\x07up_init\x00\x05\
              \x07up_step\x00\x06\x08up_reset\x00\x07",
        ],
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Op {
    Get(usize),
    Set(usize),
    Tee(usize),
    I32Const(u32),
    Const64(u64),
    WordMemory { offset: u32, store: bool },
    StreamNumber(u8),
    I32Add,
    I32Sub,
    I32Eqz,
    I64Add,
    I64Sub,
    Load8(u32),
    Store8(u32),
    If(usize),
    Loop,
    BrIf(usize),
    Call(Role),
    End,
    Return,
    Nop,
}

#[derive(Debug)]
pub struct Instruction {
    pub offset: usize,
    pub op: Op,
}
pub type Code = Vec<Instruction>;

fn leb(mut n: u32) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let low = (n & 127) as u8;
        n >>= 7;
        out.push(low | if n == 0 { 0 } else { 128 });
        if n == 0 {
            return out;
        }
    }
}

fn sleb(mut n: i64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let low = (n as u8) & 127;
        n >>= 7;
        let done = (n == 0 && low < 64) || (n == -1 && low >= 64);
        out.push(low | if done { 0 } else { 128 });
        if done {
            return out;
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    base: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], base: usize) -> Self {
        Self { data, pos: 0, base }
    }
    fn offset(&self) -> usize {
        self.base + self.pos
    }
    fn take(&mut self, count: usize) -> Answer<&'a [u8]> {
        let end = self.pos.checked_add(count).ok_or("Wasm size overflow")?;
        let result = self
            .data
            .get(self.pos..end)
            .ok_or("truncated Wasm byte vector")?;
        self.pos = end;
        Ok(result)
    }
    fn byte(&mut self) -> Answer<u8> {
        Ok(self.take(1)?[0])
    }
    fn number(&mut self) -> Answer<u32> {
        let start = self.pos;
        let mut value = 0u32;
        for shift in [0, 7, 14, 21, 28] {
            let b = self.byte()?;
            require(shift != 28 || b < 16, "Wasm u32 LEB overflow")?;
            value |= u32::from(b & 127) << shift;
            if b < 128 {
                require(
                    self.data[start..self.pos] == leb(value),
                    "non-canonical Wasm u32 LEB",
                )?;
                return Ok(value);
            }
        }
        Err("invalid Wasm u32 LEB".into())
    }

    fn signed(&mut self, width: usize) -> Answer<i64> {
        let start = self.pos;
        let mut value = 0i128;
        for shift in (0..width).step_by(7) {
            let b = self.byte()?;
            value |= i128::from(b & 127) << shift;
            if b < 128 {
                if b & 64 != 0 {
                    value -= 1i128 << (shift + 7);
                }
                let bound = 1i128 << (width - 1);
                require((-bound..bound).contains(&value), "Wasm signed LEB overflow")?;
                let value = value as i64;
                require(
                    self.data[start..self.pos] == sleb(value),
                    "non-canonical Wasm signed LEB",
                )?;
                return Ok(value);
            }
        }
        Err("invalid Wasm signed LEB".into())
    }
    fn vector(&mut self) -> Answer<Reader<'a>> {
        let len = self.number()? as usize;
        let base = self.offset();
        Ok(Reader::new(self.take(len)?, base))
    }
    fn section(&mut self, id: u8) -> Answer<Reader<'a>> {
        require(
            self.byte()? == id,
            format!("unsupported or misplaced Wasm section, expected {id}"),
        )?;
        self.vector()
    }
    fn done(&self) -> bool {
        self.pos == self.data.len()
    }
}

fn encode_line(line: &Line, roles: &[Role], role: Role) -> Answer<Vec<u8>> {
    let text = line.text.as_str();
    if let Some(symbol) = text.strip_prefix("call ") {
        let callee = Role::parse(symbol)?;
        let index = roles
            .iter()
            .position(|role| *role == callee)
            .ok_or("unresolved Wasm function")?;
        let mut bytes = vec![0x10];
        bytes.extend(leb(index as u32));
        source::exact(line, &bytes)?;
        return Ok(bytes);
    }

    if role.is_stream() {
        if let Some(op) = STREAM_NUMBERS.iter().find(|number| number.name == text) {
            let bytes = vec![op.code];
            source::exact(line, &bytes)?;
            return Ok(bytes);
        }
        if let Some((op, immediate)) = text.split_once(' ') {
            let bytes = match op {
                "i32.const" => Some((
                    0x41,
                    sleb(i64::from(
                        immediate
                            .parse::<i32>()
                            .map_err(|_| "invalid i32.const value")?,
                    )),
                )),
                "i64.const" => Some((
                    0x42,
                    sleb(
                        immediate
                            .parse::<i64>()
                            .map_err(|_| "invalid i64.const value")?,
                    ),
                )),
                "i64.load" | "i64.store" => {
                    let mut memarg = vec![0];
                    memarg.extend(leb(immediate
                        .parse::<u32>()
                        .map_err(|_| "invalid i64 memory offset")?));
                    Some((if op == "i64.load" { 0x29 } else { 0x37 }, memarg))
                }
                _ => None,
            };
            if let Some((opcode, operands)) = bytes {
                let mut encoded = vec![opcode];
                encoded.extend(operands);
                source::exact(line, &encoded)?;
                return Ok(encoded);
            }
        }
    }
    let bytes: &[u8] = match text {
        "i32.add" => &[0x6a],
        "i32.sub" => &[0x6b],
        "i32.eqz" => &[0x45],
        "i64.add" => &[0x7c],
        "i64.sub" => &[0x7d],
        "return" => &[0x0f],
        "if" => &[0x04, 0x40],
        "loop" => &[0x03, 0x40],
        "end" => &[0x0b],
        "nop" => &[0x01],
        _ => {
            for (op, opcode) in [
                ("local.get", 0x20),
                ("local.set", 0x21),
                ("local.tee", 0x22),
                ("i32.const", 0x41),
                ("i32.load8_u", 0x2d),
                ("i32.store8", 0x3a),
                ("br_if", 0x0d),
            ] {
                if let Some(value) = text.strip_prefix(op).and_then(|s| s.strip_prefix(' ')) {
                    let value = value
                        .parse::<u32>()
                        .map_err(|_| "invalid Wasm immediate".to_owned())?;
                    require(
                        op != "i32.const" || value <= 63,
                        "unsupported signed LEB form for i32.const",
                    )?;
                    let mut bytes = vec![opcode];
                    if opcode == 0x2d || opcode == 0x3a {
                        bytes.push(0);
                    }
                    bytes.extend(leb(value));
                    source::exact(line, &bytes)?;
                    return Ok(bytes);
                }
            }
            return Err(format!(
                "unsupported Wasm instruction at line {}: {text}",
                line.number
            ));
        }
    };
    source::exact(line, bytes)?;
    Ok(bytes.to_vec())
}

fn sized(out: &mut Vec<u8>, data: &[u8]) {
    out.extend(leb(data.len() as u32));
    out.extend(data);
}

pub fn link(package: &Package) -> Answer<(Vec<u8>, BuildTiming)> {
    let measuring = Span::start();
    let roles = package.stage.roles(Target::Wasm);
    let mut functions = Vec::with_capacity(roles.len());
    for &role in &roles {
        let mut body = local_declarations(role).to_vec();
        for line in &package.entries[&(Target::Wasm, role)] {
            body.extend(encode_line(line, &roles, role)?);
            require(body.len() <= 4096, "Wasm entry exceeds 4096 bytes")?;
        }
        functions.push(body);
    }
    let encode = measuring.finish();
    let measuring = Span::start();
    let mut file = MAGIC.to_vec();
    for (id, contents) in [1, 3, 5, 7].into_iter().zip(profile(package.stage)) {
        file.push(id);
        sized(&mut file, contents);
    }
    let mut bodies = leb(functions.len() as u32);
    for body in functions {
        sized(&mut bodies, &body);
    }
    file.push(10);
    sized(&mut file, &bodies);
    Ok((
        file,
        BuildTiming {
            encode,
            link: measuring.finish(),
        },
    ))
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Type {
    I32,
    I64,
}

struct StreamNumber {
    name: &'static str,
    code: u8,
    operands: &'static [Type],
    output: Type,
}

use Type::{I32, I64};

const STREAM_NUMBERS: &[StreamNumber] = &[
    StreamNumber {
        name: "i32.eq",
        code: 0x46,
        operands: &[I32, I32],
        output: I32,
    },
    StreamNumber {
        name: "i32.gt_u",
        code: 0x4b,
        operands: &[I32, I32],
        output: I32,
    },
    StreamNumber {
        name: "i32.mul",
        code: 0x6c,
        operands: &[I32, I32],
        output: I32,
    },
    StreamNumber {
        name: "i32.or",
        code: 0x72,
        operands: &[I32, I32],
        output: I32,
    },
    StreamNumber {
        name: "i64.eq",
        code: 0x51,
        operands: &[I64, I64],
        output: I32,
    },
    StreamNumber {
        name: "i64.gt_u",
        code: 0x56,
        operands: &[I64, I64],
        output: I32,
    },
    StreamNumber {
        name: "i64.mul",
        code: 0x7e,
        operands: &[I64, I64],
        output: I64,
    },
    StreamNumber {
        name: "i64.div_u",
        code: 0x80,
        operands: &[I64, I64],
        output: I64,
    },
    StreamNumber {
        name: "i64.extend_i32_u",
        code: 0xad,
        operands: &[I32],
        output: I64,
    },
];

fn local_declarations(role: Role) -> &'static [u8] {
    if role == Role::UpStep {
        b"\x02\x03\x7f\x02\x7e"
    } else {
        b"\x00"
    }
}

#[derive(Debug, Copy, Clone)]
struct Frame {
    entry: usize,
    is_loop: bool,
    height: usize,
}

fn signature(role: Role) -> (&'static [Type], &'static [Type]) {
    match role {
        Role::Add => (&[Type::I64; 2], &[Type::I64]),
        Role::Copy => (&[Type::I32; 3], &[]),
        Role::UpSpan | Role::UpCommit => (&[Type::I32; 4], &[]),
        Role::Start => (&[], &[]),
        Role::UpRequirements => (&[], &[I32]),
        Role::UpInit => (&[I32, I32, I64], &[I32]),
        Role::UpStep => (&[I32; 6], &[I32]),
        Role::UpReset => (&[I32], &[I32]),
    }
}

fn body(mut reader: Reader<'_>, role: Role, roles: &[Role]) -> Answer<Code> {
    let declared = local_declarations(role);
    require(
        reader.data.len() <= 4096 && reader.take(declared.len())? == declared,
        "unsupported Wasm locals or body size",
    )?;
    let (parameters, result) = signature(role);
    let mut locals = parameters.to_vec();
    if role == Role::UpStep {
        locals.extend([I32, I32, I32, I64, I64]);
    }
    let mut stack = Vec::new();
    let mut frames: Vec<Frame> = Vec::new();
    let mut code: Code = Vec::new();
    let mut returning = false;
    while !reader.done() {
        let offset = reader.offset();
        let opcode = reader.byte()?;
        let floor = frames.last().map_or(0, |f| f.height);
        let pop = |stack: &mut Vec<Type>, ty: Type| {
            require(
                stack.len() > floor && stack.pop() == Some(ty),
                format!("Wasm operand type at byte {offset}"),
            )
        };
        require(
            !returning || opcode == 0x0b,
            format!("unsupported bytes after return at {offset}"),
        )?;
        let op = match opcode {
            0x20..=0x22 => {
                let local = reader.number()? as usize;
                let ty = *locals
                    .get(local)
                    .ok_or_else(|| format!("invalid local at byte {offset}"))?;
                match opcode {
                    0x20 => {
                        stack.push(ty);
                        Op::Get(local)
                    }
                    0x21 => {
                        pop(&mut stack, ty)?;
                        Op::Set(local)
                    }
                    _ => {
                        pop(&mut stack, ty)?;
                        stack.push(ty);
                        Op::Tee(local)
                    }
                }
            }
            0x41 if role.is_stream() => Op::I32Const({
                stack.push(I32);
                reader.signed(32)? as u32
            }),
            0x42 if role.is_stream() => {
                stack.push(I64);
                Op::Const64(reader.signed(64)? as u64)
            }
            0x41 => {
                let n = reader.byte()?;
                require(n <= 63, format!("unsupported i32.const at byte {offset}"))?;
                stack.push(Type::I32);
                Op::I32Const(u32::from(n))
            }
            0x6a | 0x6b | 0x7c | 0x7d => {
                let ty = if opcode < 0x7c { Type::I32 } else { Type::I64 };
                pop(&mut stack, ty)?;
                pop(&mut stack, ty)?;
                stack.push(ty);
                match opcode {
                    0x6a => Op::I32Add,
                    0x6b => Op::I32Sub,
                    0x7c => Op::I64Add,
                    _ => Op::I64Sub,
                }
            }
            0x45 => {
                pop(&mut stack, Type::I32)?;
                stack.push(Type::I32);
                Op::I32Eqz
            }
            0x29 | 0x37 if role.is_stream() => {
                require(
                    reader.number()? == 0,
                    format!("unsupported i64 alignment at byte {offset}"),
                )?;
                let store = opcode == 0x37;
                let displacement = reader.number()?;
                if store {
                    pop(&mut stack, I64)?;
                }
                pop(&mut stack, I32)?;
                if !store {
                    stack.push(I64);
                }
                Op::WordMemory {
                    offset: displacement,
                    store,
                }
            }
            0x2d | 0x3a => {
                require(
                    reader.number()? == 0,
                    format!("unsupported memory alignment at byte {offset}"),
                )?;
                let disp = reader.number()?;
                pop(&mut stack, Type::I32)?;
                if opcode == 0x2d {
                    stack.push(Type::I32);
                    Op::Load8(disp)
                } else {
                    pop(&mut stack, Type::I32)?;
                    Op::Store8(disp)
                }
            }
            0x03 | 0x04 => {
                require(
                    reader.byte()? == 0x40,
                    format!("only void block types at byte {offset}"),
                )?;
                if opcode == 0x04 {
                    pop(&mut stack, Type::I32)?;
                }
                let is_loop = opcode == 0x03;
                frames.push(Frame {
                    entry: code.len(),
                    is_loop,
                    height: stack.len(),
                });
                if is_loop { Op::Loop } else { Op::If(0) }
            }
            0x0d => {
                let depth = reader.number()? as usize;
                let index = frames
                    .len()
                    .checked_sub(depth + 1)
                    .ok_or("invalid Wasm label depth")?;
                let target = frames[index];
                pop(&mut stack, Type::I32)?;
                require(
                    target.is_loop && stack.len() == target.height,
                    format!("unsupported branch shape at byte {offset}"),
                )?;
                Op::BrIf(target.entry + 1)
            }
            0x10 => {
                let to = reader.number()? as usize;
                let callee = *roles.get(to).ok_or("invalid Wasm function index")?;
                require(
                    matches!(
                        (role, callee),
                        (Role::UpCommit, Role::UpSpan | Role::Copy)
                            | (Role::UpStep, Role::UpCommit)
                    ),
                    format!("unapproved Wasm call target at file byte {offset}"),
                )?;
                let (inputs, outputs) = signature(callee);
                for ty in inputs.iter().rev() {
                    pop(&mut stack, *ty)?;
                }
                stack.extend_from_slice(outputs);
                Op::Call(callee)
            }
            0x0b => {
                if let Some(frame) = frames.pop() {
                    require(
                        returning || stack.len() == frame.height,
                        format!("invalid void block result at byte {offset}"),
                    )?;
                    stack.truncate(frame.height);
                    returning = false;
                    let next = code.len() + 1;
                    if !frame.is_loop {
                        code[frame.entry].op = Op::If(next);
                    }
                    Op::End
                } else {
                    require(
                        reader.done() && (returning || stack == result),
                        "invalid Wasm function result or trailing bytes",
                    )?;
                    code.push(Instruction {
                        offset,
                        op: Op::Return,
                    });
                    return Ok(code);
                }
            }
            0x0f => {
                // A return may discard enclosing operands, but this profile needs only empty
                // enclosing stacks and explicit ABI results.
                require(
                    stack == result && floor == 0,
                    format!("invalid return operands at byte {offset}"),
                )?;
                returning = true;
                Op::Return
            }
            0x01 => Op::Nop,
            _ => {
                if role.is_stream()
                    && let Some(number) = STREAM_NUMBERS.iter().find(|number| number.code == opcode)
                {
                    for ty in number.operands {
                        pop(&mut stack, *ty)?;
                    }
                    stack.push(number.output);
                    code.push(Instruction {
                        offset,
                        op: Op::StreamNumber(opcode),
                    });
                    continue;
                }
                return Err(format!(
                    "unsupported Wasm opcode 0x{opcode:02x} at file byte {offset}"
                ));
            }
        };
        code.push(Instruction { offset, op });
    }
    Err("Wasm function has no terminating end".into())
}

pub fn inspect(bytes: &[u8], stage: Stage) -> Answer<BTreeMap<Role, Code>> {
    let mut reader = Reader::new(bytes, 0);
    require(reader.take(8)? == MAGIC, "invalid Wasm magic or version")?;
    for (id, expected) in [1, 3, 5, 7].into_iter().zip(profile(stage)) {
        // The loader profile fixes the signatures, exports and a single one-page memory.
        require(
            reader.section(id)?.data == expected,
            format!("unsupported Wasm section {id} shape"),
        )?;
    }
    let mut code = reader.section(10)?;
    let roles = stage.roles(Target::Wasm);
    require(
        code.number()? as usize == roles.len(),
        "wrong Wasm function count",
    )?;
    let mut result = BTreeMap::new();
    for &role in &roles {
        result.insert(role, body(code.vector()?, role, &roles)?);
    }
    require(
        code.done() && reader.done(),
        "unsupported trailing Wasm sections or function data",
    )?;
    Ok(result)
}
