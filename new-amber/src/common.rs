use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

pub type Answer<T> = Result<T, String>;
pub const ADD: &str = "add.u64.v1";
pub const COPY: &str = "copy.bytes.v1";
pub const CAP: usize = 8;
pub const FUEL: usize = 192;

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub enum Target {
    #[serde(rename = "x86-64-linux")]
    Native,
    #[serde(rename = "wasm32-core")]
    Wasm,
}

impl Target {
    pub const ALL: [Self; 2] = [Self::Native, Self::Wasm];
    pub fn parse(s: &str) -> Answer<Self> {
        match s {
            "x86-64-linux" => Ok(Self::Native),
            "wasm32-core" => Ok(Self::Wasm),
            _ => Err(format!("unsupported target {s}")),
        }
    }
    pub fn filename(self) -> &'static str {
        match self {
            Self::Native => "p0.elf",
            Self::Wasm => "p0.wasm",
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Start,
    Add,
    Copy,
}

impl Role {
    pub fn parse(s: &str) -> Answer<Self> {
        match s {
            "start" => Ok(Self::Start),
            "add" => Ok(Self::Add),
            "copy" => Ok(Self::Copy),
            _ => Err(format!("unknown entry role {s}")),
        }
    }
    pub fn contract(self) -> Option<&'static str> {
        match self {
            Self::Start => None,
            Self::Add => Some(ADD),
            Self::Copy => Some(COPY),
        }
    }
}

pub fn require(ok: bool, message: impl Into<String>) -> Answer<()> {
    if ok { Ok(()) } else { Err(message.into()) }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn digest(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

pub fn read(path: &Path) -> Answer<Vec<u8>> {
    let max = 4 * 1024 * 1024;
    let metadata = fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    require(
        metadata.is_file() && metadata.len() <= max,
        format!("invalid file {}", path.display()),
    )?;
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    require(bytes.len() as u64 <= max, "file exceeds size limit")?;
    Ok(bytes)
}

pub fn parse_json<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Answer<T> {
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Answer<()> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    bytes.push(b'\n');
    fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}
