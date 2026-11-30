use crate::value::Builtin;

#[derive(Clone, Copy, PartialEq)]
#[repr(i32)]
pub(crate) enum Arithmetic {
    Add,
    Sub,
    Mul,
    Neg,
    Equal,
    Different,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Div,
    Mod,
}

impl Arithmetic {
    pub(super) fn from_builtin(op: Builtin) -> Option<Self> {
        Some(match op {
            Builtin::Add => Self::Add,
            Builtin::Sub => Self::Sub,
            Builtin::Mul => Self::Mul,
            Builtin::Neg => Self::Neg,
            Builtin::Equal | Builtin::IntEqual => Self::Equal,
            Builtin::Different => Self::Different,
            Builtin::Less => Self::Less,
            Builtin::LessEqual => Self::LessEqual,
            Builtin::Greater => Self::Greater,
            Builtin::GreaterEqual => Self::GreaterEqual,
            Builtin::Div => Self::Div,
            Builtin::Mod => Self::Mod,
            _ => return None,
        })
    }

    pub(crate) fn opcode(self) -> i32 {
        super::COMMAND_INTEGER_BASE + self as i32
    }

    pub(crate) fn arity(self) -> usize {
        if self == Self::Neg { 1 } else { 2 }
    }

    #[cfg(any(feature = "command-runtime", feature = "compiler-runtime"))]
    pub(crate) fn from_opcode(opcode: i32) -> Option<Self> {
        [
            Self::Add,
            Self::Sub,
            Self::Mul,
            Self::Neg,
            Self::Equal,
            Self::Different,
            Self::Less,
            Self::LessEqual,
            Self::Greater,
            Self::GreaterEqual,
            Self::Div,
            Self::Mod,
        ]
        .into_iter()
        .find(|operation| operation.opcode() == opcode)
    }
}
