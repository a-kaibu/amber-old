use crate::{
    common::*,
    metrics::{BuildTiming, Span},
    native_stream::INSTRUCTIONS as STREAM_INSTRUCTIONS,
    source::{self, Line, Package},
};
use std::collections::BTreeMap;

pub const TEXT: usize = 120;
const BASE: u64 = 0x400000;
pub const VECTOR_BYTES: u64 = 16;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Reg {
    A,
    D,
    S,
    N,
    C,
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum Branch {
    Zero,
    Nonzero,
    Above,
    Below,
    Always,
}

impl Branch {
    fn encoding(self) -> &'static [u8] {
        match self {
            Self::Zero => &[0x0f, 0x84],
            Self::Nonzero => &[0x0f, 0x85],
            Self::Above => &[0x0f, 0x87],
            Self::Below => &[0x0f, 0x82],
            Self::Always => &[0xe9],
        }
    }
}

const STREAM_BRANCHES: &[(&str, Branch)] = &[
    ("jz near ", Branch::Zero),
    ("jnz near ", Branch::Nonzero),
    ("ja near ", Branch::Above),
    ("jb near ", Branch::Below),
    ("jmp near ", Branch::Always),
];

#[derive(Debug, Clone, Eq, PartialEq)]
pub enum Op {
    Mov(Reg, Reg),
    Imm(Reg, u32),
    Add,
    Sub,
    Test(Reg),
    Inc(Reg),
    Dec(Reg),
    Load,
    Store,
    AddByte,
    Push(Reg),
    Pop(Reg),
    Jump(bool, usize),
    NearJump(Branch, usize),
    VectorCompare,
    VectorJump { below: bool, to: usize },
    VectorLoad { bank: usize, base: Reg },
    VectorStore,
    VectorAdd { subtract: bool },
    VectorAdvance(Reg),
    Stream(&'static str),
    Call(usize),
    Ret,
    Syscall,
    Nop,
}

const SSE2: &[(&str, &[u8], Op)] = &[
    ("cmp rcx, 16", b"\x48\x83\xf9\x10", Op::VectorCompare),
    (
        "movdqu xmm0, [rsi]",
        b"\xf3\x0f\x6f\x06",
        Op::VectorLoad {
            bank: 0,
            base: Reg::S,
        },
    ),
    (
        "movdqu xmm1, [rdx]",
        b"\xf3\x0f\x6f\x0a",
        Op::VectorLoad {
            bank: 1,
            base: Reg::N,
        },
    ),
    (
        "paddb xmm0, xmm1",
        b"\x66\x0f\xfc\xc1",
        Op::VectorAdd { subtract: false },
    ),
    (
        "psubb xmm0, xmm1",
        b"\x66\x0f\xf8\xc1",
        Op::VectorAdd { subtract: true },
    ),
    ("movdqu [rdi], xmm0", b"\xf3\x0f\x7f\x07", Op::VectorStore),
    (
        "add rsi, 16",
        b"\x48\x83\xc6\x10",
        Op::VectorAdvance(Reg::S),
    ),
    (
        "add rdx, 16",
        b"\x48\x83\xc2\x10",
        Op::VectorAdvance(Reg::N),
    ),
    (
        "add rdi, 16",
        b"\x48\x83\xc7\x10",
        Op::VectorAdvance(Reg::D),
    ),
    (
        "sub rcx, 16",
        b"\x48\x83\xe9\x10",
        Op::VectorAdvance(Reg::C),
    ),
];

pub type Code = BTreeMap<usize, (Op, usize)>;

fn target(next: usize, displacement: i64) -> Answer<usize> {
    usize::try_from(next as i64 + displacement).map_err(|_| "negative branch target".into())
}

fn decode(bytes: &[u8], start: usize, end: usize, role: Role, sse2: bool) -> Answer<Code> {
    let mut code = Code::new();
    let mut at = start;
    while at < end {
        let b = &bytes[at..end];
        let (op, size) = match b {
            [0x48, 0x89, 0xf8, ..] => (Op::Mov(Reg::A, Reg::D), 3),
            [0x48, 0x89, 0xc7, ..] => (Op::Mov(Reg::D, Reg::A), 3),
            [0x48, 0x01, 0xf0, ..] => (Op::Add, 3),
            [0x48, 0x29, 0xf0, ..] => (Op::Sub, 3),
            [0x48, 0x85, 0xd2, ..] => (Op::Test(Reg::N), 3),
            [0x48, 0x85, 0xc9, ..] => (Op::Test(Reg::C), 3),
            [0x48, 0xff, 0xc6, ..] => (Op::Inc(Reg::S), 3),
            [0x48, 0xff, 0xc7, ..] => (Op::Inc(Reg::D), 3),
            [0x48, 0xff, 0xc2, ..] => (Op::Inc(Reg::N), 3),
            [0x48, 0xff, 0xca, ..] => (Op::Dec(Reg::N), 3),
            [0x48, 0xff, 0xc9, ..] => (Op::Dec(Reg::C), 3),
            [0x0f, 0xb6, 0x06, ..] => (Op::Load, 3),
            [0x88, 0x07, ..] => (Op::Store, 2),
            [0x02, 0x02, ..] => (Op::AddByte, 2),
            [0x51 | 0x52 | 0x56 | 0x57 | 0x59 | 0x5a | 0x5e | 0x5f, ..] => {
                let reg = match b[0] & 7 {
                    1 => Reg::C,
                    2 => Reg::N,
                    6 => Reg::S,
                    _ => Reg::D,
                };
                (
                    if b[0] & 8 == 0 {
                        Op::Push(reg)
                    } else {
                        Op::Pop(reg)
                    },
                    1,
                )
            }
            [0x74 | 0x75, disp, ..] => (
                Op::Jump(b[0] == 0x74, target(at + 2, *disp as i8 as i64)?),
                2,
            ),
            [0xe8, a, b, c, d, ..] => (
                Op::Call(target(at + 5, i32::from_le_bytes([*a, *b, *c, *d]) as i64)?),
                5,
            ),
            [0xb8 | 0xbe | 0xbf, a, c, d, e, ..] => {
                let reg = match b[0] {
                    0xb8 => Reg::A,
                    0xbe => Reg::S,
                    _ => Reg::D,
                };
                (Op::Imm(reg, u32::from_le_bytes([*a, *c, *d, *e])), 5)
            }
            [0xc3, ..] => (Op::Ret, 1),
            [0x0f, 0x05, ..] => (Op::Syscall, 2),
            [0x90, ..] => (Op::Nop, 1),
            [0x72 | 0xeb, displacement, ..] if sse2 && role == Role::UpSpan => (
                Op::VectorJump {
                    below: b[0] == 0x72,
                    to: target(at + 2, *displacement as i8 as i64)?,
                },
                2,
            ),
            _ if sse2 && role == Role::UpSpan => SSE2
                .iter()
                .find(|(_, prefix, _)| b.starts_with(prefix))
                .map(|(_, prefix, op)| (op.clone(), prefix.len()))
                .ok_or_else(|| format!("unsupported SSE2 instruction at file byte {at}"))?,
            _ if role.is_stream() => decode_stream(b, at)?,
            _ => {
                return Err(format!(
                    "unsupported x86-64 encoding at file byte {at}: {}",
                    hex(&b[..b.len().min(6)])
                ));
            }
        };
        code.insert(at, (op, at + size));
        at += size;
    }
    for (at, (op, _)) in &code {
        if let Op::Jump(_, to) | Op::NearJump(_, to) | Op::VectorJump { to, .. } = op {
            require(
                code.contains_key(to),
                format!("branch at file byte {at} leaves the entry or targets an operand"),
            )?;
        }
    }
    Ok(code)
}

fn decode_stream(bytes: &[u8], at: usize) -> Answer<(Op, usize)> {
    for &(_, branch) in STREAM_BRANCHES {
        let prefix = branch.encoding();
        if let Some(operand) = bytes.strip_prefix(prefix) {
            let data = operand.get(..4).ok_or("truncated x86-64 branch")?;
            let size = prefix.len() + 4;
            let displacement = i32::from_le_bytes(data.try_into().unwrap());
            return Ok((
                Op::NearJump(branch, target(at + size, i64::from(displacement))?),
                size,
            ));
        }
    }
    STREAM_INSTRUCTIONS
        .iter()
        .find_map(|&(name, encoding)| {
            bytes
                .starts_with(encoding)
                .then_some((Op::Stream(name), encoding.len()))
        })
        .ok_or_else(|| format!("unsupported stream instruction at file byte {at}"))
}

enum Encoded<'a> {
    Bytes(Vec<u8>),
    Jump(u8, &'a str),
    NearJump(Branch, &'a str),
    Call(Role),
}

impl Encoded<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Bytes(b) => b.len(),
            Self::Jump(..) => 2,
            Self::NearJump(branch, _) => branch.encoding().len() + 4,
            Self::Call(_) => 5,
        }
    }
}

fn instruction(text: &str, role: Role, sse2: bool) -> Answer<Encoded<'_>> {
    if sse2 && role == Role::UpSpan {
        if let Some((_, encoding, _)) = SSE2.iter().find(|(name, _, _)| text == *name) {
            return Ok(Encoded::Bytes(encoding.to_vec()));
        }
        if let Some(label) = text.strip_prefix("jb ") {
            return Ok(Encoded::Jump(0x72, label));
        }
        if let Some(label) = text.strip_prefix("jmp ") {
            return Ok(Encoded::Jump(0xeb, label));
        }
    }
    if role.is_stream() {
        for &(mnemonic, branch) in STREAM_BRANCHES {
            if let Some(label) = text.strip_prefix(mnemonic) {
                return Ok(Encoded::NearJump(branch, label));
            }
        }
        if let Some(&(_, bytes)) = STREAM_INSTRUCTIONS.iter().find(|&&(name, _)| name == text) {
            return Ok(Encoded::Bytes(bytes.to_vec()));
        }
    }
    let bytes: &[u8] = match text {
        "mov rax, rdi" => &[0x48, 0x89, 0xf8],
        "mov rdi, rax" => &[0x48, 0x89, 0xc7],
        "add rax, rsi" => &[0x48, 0x01, 0xf0],
        "sub rax, rsi" => &[0x48, 0x29, 0xf0],
        "test rdx, rdx" => &[0x48, 0x85, 0xd2],
        "test rcx, rcx" => &[0x48, 0x85, 0xc9],
        "inc rsi" => &[0x48, 0xff, 0xc6],
        "inc rdi" => &[0x48, 0xff, 0xc7],
        "inc rdx" => &[0x48, 0xff, 0xc2],
        "dec rdx" => &[0x48, 0xff, 0xca],
        "dec rcx" => &[0x48, 0xff, 0xc9],
        "movzx eax, byte [rsi]" => &[0x0f, 0xb6, 0x06],
        "mov byte [rdi], al" => &[0x88, 0x07],
        "add al, byte [rdx]" => &[0x02, 0x02],
        "push rcx" => &[0x51],
        "push rdx" => &[0x52],
        "push rsi" => &[0x56],
        "push rdi" => &[0x57],
        "pop rcx" => &[0x59],
        "pop rdx" => &[0x5a],
        "pop rsi" => &[0x5e],
        "pop rdi" => &[0x5f],
        "ret" => &[0xc3],
        "syscall" => &[0x0f, 0x05],
        "nop" => &[0x90],
        _ => {
            if let Some(label) = text.strip_prefix("jz ") {
                return Ok(Encoded::Jump(0x74, label));
            }
            if let Some(label) = text.strip_prefix("jnz ") {
                return Ok(Encoded::Jump(0x75, label));
            }
            if let Some(role) = text.strip_prefix("call ") {
                return Ok(Encoded::Call(Role::parse(role)?));
            }
            for (register, opcode) in [("edi", 0xbf), ("esi", 0xbe), ("eax", 0xb8)] {
                if let Some(value) = text.strip_prefix(&format!("mov {register}, ")) {
                    let value = value
                        .parse::<u32>()
                        .map_err(|_| "invalid imm32".to_owned())?;
                    let mut result = vec![opcode];
                    result.extend(value.to_le_bytes());
                    return Ok(Encoded::Bytes(result));
                }
            }
            return Err(format!("unsupported x86-64 instruction {text}"));
        }
    };
    Ok(Encoded::Bytes(bytes.to_vec()))
}

struct Body<'a> {
    instructions: Vec<(&'a Line, Encoded<'a>)>,
    labels: BTreeMap<&'a str, usize>,
    size: usize,
}

impl<'a> Body<'a> {
    fn parse(lines: &'a [Line], role: Role, sse2: bool) -> Answer<Self> {
        let mut body = Self {
            instructions: Vec::new(),
            labels: BTreeMap::new(),
            size: 0,
        };
        for line in lines {
            if let Some(label) = line.text.strip_suffix(':') {
                require(
                    !label.is_empty()
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        && line.exact.is_none()
                        && body.labels.insert(label, body.size).is_none(),
                    "invalid or duplicate label",
                )?;
            } else {
                let op = instruction(&line.text, role, sse2)
                    .map_err(|e| format!("line {}: {e}", line.number))?;
                body.size += op.len();
                require(body.size <= 4096, "native entry exceeds 4096 bytes")?;
                body.instructions.push((line, op));
            }
        }
        require(body.size > 0, "empty native entry")?;
        Ok(body)
    }

    fn link(&self, at: usize, symbols: &BTreeMap<Role, (usize, usize)>) -> Answer<Vec<u8>> {
        let mut result = Vec::with_capacity(self.size);
        for (line, encoded) in &self.instructions {
            let pos = result.len();
            let bytes = match encoded {
                Encoded::Bytes(b) => b.clone(),
                Encoded::Jump(op, label) => {
                    let dest = self
                        .labels
                        .get(label)
                        .ok_or_else(|| format!("unresolved label {label}"))?;
                    let disp = i8::try_from(*dest as i64 - (pos + 2) as i64)
                        .map_err(|_| "short branch outside rel8 range")?;
                    vec![*op, disp as u8]
                }
                Encoded::NearJump(branch, label) => {
                    let dest = self
                        .labels
                        .get(label)
                        .ok_or_else(|| format!("unresolved label {label}"))?;
                    let disp = i32::try_from(*dest as i64 - (pos + encoded.len()) as i64)
                        .map_err(|_| "branch outside rel32 range")?;
                    [branch.encoding(), &disp.to_le_bytes()].concat()
                }
                Encoded::Call(role) => {
                    let (dest, _) = symbols.get(role).ok_or("unresolved call")?;
                    let disp = i32::try_from(*dest as i64 - (at + pos + 5) as i64)
                        .map_err(|_| "call outside rel32 range")?;
                    [vec![0xe8], disp.to_le_bytes().to_vec()].concat()
                }
            };
            source::exact(line, &bytes)?;
            result.extend(bytes);
        }
        Ok(result)
    }
}

pub(crate) fn link_text(
    package: &Package,
    origin: usize,
    startup: bool,
) -> Answer<(Vec<u8>, BTreeMap<Role, (usize, usize)>, BuildTiming)> {
    let measuring = Span::start();
    let mut bodies = BTreeMap::new();
    for role in package
        .stage
        .roles(Target::Native)
        .into_iter()
        .filter(|role| startup || *role != Role::Start)
    {
        let body = Body::parse(
            &package.entries[&(Target::Native, role)],
            role,
            package.stage.has_sse2(),
        )?;
        bodies.insert(role, body);
    }
    let encode = measuring.finish();
    let measuring = Span::start();
    let mut symbols = BTreeMap::new();
    let mut end = origin;
    for (&role, body) in &bodies {
        symbols.insert(role, (end, end + body.size));
        end += body.size;
    }
    let mut text = Vec::with_capacity(end - origin);
    for (role, body) in &bodies {
        text.extend(body.link(symbols[role].0, &symbols)?);
    }
    Ok((
        text,
        symbols,
        BuildTiming {
            encode,
            link: measuring.finish(),
        },
    ))
}

pub fn link(package: &Package) -> Answer<(Vec<u8>, BTreeMap<Role, (usize, usize)>, BuildTiming)> {
    let (text, symbols, mut timing) = link_text(package, TEXT, true)?;
    let measuring = Span::start();
    let end = TEXT + text.len();
    let mut file = Vec::with_capacity(end);
    file.extend(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
    file.extend(2u16.to_le_bytes());
    file.extend(62u16.to_le_bytes());
    file.extend(1u32.to_le_bytes());
    file.extend((BASE + TEXT as u64).to_le_bytes());
    file.extend(64u64.to_le_bytes());
    file.extend(0u64.to_le_bytes());
    file.extend(0u32.to_le_bytes());
    for word in [64u16, 56, 1, 0, 0, 0] {
        file.extend(word.to_le_bytes());
    }
    file.extend(1u32.to_le_bytes());
    file.extend(5u32.to_le_bytes());
    for word in [0, BASE, BASE, end as u64, end as u64, 4096] {
        file.extend(word.to_le_bytes());
    }
    file.extend(text);
    timing.link = timing.link.then(measuring.finish());
    Ok((file, symbols, timing))
}

pub fn inspect(
    bytes: &[u8],
    spans: &BTreeMap<Role, (usize, usize)>,
    stage: Stage,
) -> Answer<BTreeMap<Role, Code>> {
    let roles = stage.roles(Target::Native);
    require(
        bytes.len() >= TEXT && bytes.len() <= TEXT + roles.len() * 4096,
        "invalid ELF length",
    )?;
    let u16_at = |i| u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap());
    let u32_at = |i| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
    let u64_at = |i| u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
    require(
        &bytes[..16] == b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0"
            && u16_at(16) == 2
            && u16_at(18) == 62
            && u32_at(20) == 1
            && u64_at(32) == 64
            && u64_at(40) == 0
            && u32_at(48) == 0
            && u16_at(52) == 64
            && u16_at(54) == 56
            && u16_at(56) == 1
            && bytes[58..64] == [0; 6],
        "unsupported ELF header",
    )?;
    require(
        u32_at(64) == 1
            && u32_at(68) == 5
            && u64_at(72) == 0
            && u64_at(80) == BASE
            && u64_at(88) == BASE
            && u64_at(96) == bytes.len() as u64
            && u64_at(104) == u64_at(96)
            && u64_at(112) == 4096,
        "unsupported ELF load conditions",
    )?;
    require(
        u64_at(24) == BASE + TEXT as u64,
        "incorrect ELF startup address",
    )?;
    inspect_text(bytes, spans, stage, TEXT..bytes.len(), true)
}

pub(crate) fn inspect_text(
    bytes: &[u8],
    spans: &BTreeMap<Role, (usize, usize)>,
    stage: Stage,
    text: std::ops::Range<usize>,
    startup: bool,
) -> Answer<BTreeMap<Role, Code>> {
    let roles: Vec<_> = stage
        .roles(Target::Native)
        .into_iter()
        .filter(|role| startup || *role != Role::Start)
        .collect();
    require(
        text.start <= text.end && text.end <= bytes.len() && spans.len() == roles.len(),
        "incorrect component text range or entry set",
    )?;
    let mut out = BTreeMap::new();
    let mut cursor = text.start;
    for role in roles {
        let &(start, end) = spans.get(&role).ok_or("missing ELF entry")?;
        require(
            start == cursor && end > start && end <= text.end && end - start <= 4096,
            "ELF entry ranges must cover the loaded code consecutively",
        )?;
        out.insert(role, decode(bytes, start, end, role, stage.has_sse2())?);
        cursor = end;
    }
    if stage.has_sse2() {
        require(
            out[&Role::UpSpan]
                .values()
                .any(|(op, _)| *op == Op::VectorStore),
            "SSE2 profile requires an executable vector store in up_span",
        )?;
    }
    require(cursor == text.end, "unidentified executable bytes")?;
    for (role, code) in &out {
        for (at, (op, _)) in code {
            if let Op::Call(to) = op {
                let allowed = match role {
                    Role::Start => *to == spans[&Role::Add].0,
                    Role::UpCommit => [Role::UpSpan, Role::Copy]
                        .into_iter()
                        .any(|callee| *to == spans[&callee].0),
                    Role::UpStep => *to == spans[&Role::UpCommit].0,
                    _ => false,
                };
                require(allowed, format!("unapproved call target at file byte {at}"))?;
            }
            if matches!(op, Op::Push(_) | Op::Pop(_)) {
                require(
                    *role == Role::UpCommit,
                    format!("unapproved stack operation at file byte {at}"),
                )?;
            }
            if *op == Op::Syscall {
                require(
                    *role == Role::Start,
                    format!("syscall outside startup at file byte {at}"),
                )?;
            }
        }
    }
    Ok(out)
}
