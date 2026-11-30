use crate::filesystem::containing_directory;
use crate::ir::Answer;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Grant {
    File(PathBuf),
    Text(String),
    Bytes(String),
}

#[derive(Deserialize)]
struct Manifest(
    #[serde(deserialize_with = "crate::project::unique_policy_map")] BTreeMap<String, Grant>,
);

enum Entry {
    File(PathBuf),
    Inline(Vec<u8>),
}

#[derive(Default)]
pub(super) struct Files(BTreeMap<String, Entry>);

impl Files {
    pub(super) fn open(path: &Path) -> Answer<Self> {
        let manifest: Manifest = serde_json::from_slice(&crate::read(path)?)
            .map_err(|error| format!("E_FILES: {}: {error}", path.display()))?;
        let directory = containing_directory(path);
        let entries = manifest
            .0
            .into_iter()
            .map(|(name, grant)| {
                let entry = match grant {
                    Grant::File(path) => Entry::File(directory.join(path)),
                    Grant::Text(text) => Entry::Inline(text.into_bytes()),
                    Grant::Bytes(hex) => Entry::Inline(
                        crate::text::from_json(serde_json::json!({ "bytes": hex }))
                            .map_err(|error| format!("E_FILES: grant {name:?}: {error}"))?,
                    ),
                };
                Ok((name, entry))
            })
            .collect::<Answer<_>>()?;
        Ok(Self(entries))
    }

    pub(super) fn read(&self, name: &[u8]) -> Answer<Option<Vec<u8>>> {
        let Some(entry) = str::from_utf8(name).ok().and_then(|name| self.0.get(name)) else {
            return Ok(None);
        };
        match entry {
            Entry::Inline(value) => Ok(Some(value.clone())),
            Entry::File(path) => {
                let read = || {
                    if !fs::metadata(path)?.is_file() {
                        return Err(std::io::Error::other("expected a regular file"));
                    }
                    fs::read(path)
                };
                match read() {
                    Ok(data) => Ok(Some(data)),
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(format!("E_FILES: {}: {error}", path.display())),
                }
            }
        }
    }
}
