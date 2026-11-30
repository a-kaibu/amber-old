use crate::value::{Builtin, Kind};

pub(crate) const BYTE_COMMAND: &[u8] = b"amber-byte-command-v1\n";

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct ByteCommand {
    pub compiler_source: bool,
    pub integers: Vec<String>,
    pub text: Vec<Vec<u8>>,
}

pub(crate) const COMPILER_COMMAND: &[u8] = b"amber-compiler-code-v1\n";

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct CompilerCommand {
    pub arity: usize,
    pub entries: std::collections::BTreeMap<String, Entry>,
    #[serde(default)]
    pub image_sha256: Option<[u8; 32]>,
    pub integers: Vec<String>,
    pub text: Vec<Vec<u8>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Entry {
    pub index: usize,
    pub arity: usize,
}

#[derive(Clone, Copy)]
#[repr(i32)]
pub(crate) enum Operation {
    Byte = 96,
    Concat,
    Equal,
    Different,
    Fail,
    Length,
    Literal,
    Quote,
    Slice,
    Format,
    Solve,
    Enter,
    KeepInteger,
    KeepText,
    Leave,
    RetainInteger,
    RetainText,
    Restart,
    Octet,
}

impl Operation {
    pub(super) fn from_builtin(builtin: Builtin, first: Kind) -> Option<Self> {
        Some(match builtin {
            Builtin::Byte => Self::Byte,
            Builtin::Octet => Self::Octet,
            Builtin::Concat => Self::Concat,
            Builtin::TextEqual => Self::Equal,
            Builtin::Equal if first == Kind::Text => Self::Equal,
            Builtin::Different if first == Kind::Text => Self::Different,
            Builtin::Fail => Self::Fail,
            Builtin::Length => Self::Length,
            Builtin::Literal => Self::Literal,
            Builtin::Quote => Self::Quote,
            Builtin::Slice => Self::Slice,
            Builtin::Format => Self::Format,
            Builtin::Solve => Self::Solve,
            _ => return None,
        })
    }

    pub(super) fn arity(self) -> usize {
        match self {
            Self::Enter | Self::Leave | Self::Restart => 0,
            Self::Slice => 3,
            Self::Byte | Self::Concat | Self::Equal | Self::Different | Self::Literal => 2,
            _ => 1,
        }
    }

    #[cfg(any(feature = "command-runtime", feature = "compiler-runtime"))]
    pub(crate) fn from_opcode(opcode: i32) -> Option<Self> {
        [
            Self::Byte,
            Self::Concat,
            Self::Equal,
            Self::Different,
            Self::Fail,
            Self::Length,
            Self::Literal,
            Self::Quote,
            Self::Slice,
            Self::Format,
            Self::Solve,
            Self::Enter,
            Self::KeepInteger,
            Self::KeepText,
            Self::Leave,
            Self::RetainInteger,
            Self::RetainText,
            Self::Restart,
            Self::Octet,
        ]
        .into_iter()
        .find(|operation| *operation as i32 == opcode)
    }

    #[cfg(any(feature = "command-runtime", feature = "compiler-runtime"))]
    pub(crate) fn builtin(self) -> Option<Builtin> {
        Some(match self {
            Self::Byte => Builtin::Byte,
            Self::Octet => Builtin::Octet,
            Self::Concat => Builtin::Concat,
            Self::Equal => Builtin::TextEqual,
            Self::Different => Builtin::Different,
            Self::Fail => Builtin::Fail,
            Self::Length => Builtin::Length,
            Self::Literal => Builtin::Literal,
            Self::Quote => Builtin::Quote,
            Self::Slice => Builtin::Slice,
            Self::Format => Builtin::Format,
            Self::Solve => Builtin::Solve,
            _ => return None,
        })
    }

    #[cfg(any(feature = "command-runtime", feature = "compiler-runtime"))]
    pub(crate) fn kinds(self) -> &'static [Kind] {
        use Kind::{Int, Text};
        match self {
            Self::Format | Self::Octet => &[Int],
            Self::Byte | Self::Literal => &[Text, Int],
            Self::Concat | Self::Equal | Self::Different => &[Text, Text],
            Self::Slice => &[Text, Int, Int],
            Self::Fail | Self::Length | Self::Quote | Self::Solve => &[Text],
            _ => &[],
        }
    }
}
