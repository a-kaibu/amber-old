use crate::filesystem::{AtomicFile, atomic_write, containing_directory};
use crate::ir::Answer;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::{self, File, Permissions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Grant {
    File(PathBuf),
    Output(PathBuf),
    Update(PathBuf),
    Text(String),
    Bytes(String),
}

#[derive(Deserialize)]
struct Manifest(
    #[serde(deserialize_with = "crate::project::unique_policy_map")] BTreeMap<String, Grant>,
);

enum Entry {
    File(PathBuf),
    Output(PathBuf),
    Update(PathBuf),
    Inline(Vec<u8>),
}

#[derive(Default)]
pub(super) struct Files {
    entries: BTreeMap<String, Entry>,
    staged: BTreeMap<Vec<u8>, AtomicFile>,
}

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
                    Grant::Output(path) => Entry::Output(directory.join(path)),
                    Grant::Update(path) => Entry::Update(directory.join(path)),
                    Grant::Text(text) => Entry::Inline(text.into_bytes()),
                    Grant::Bytes(hex) => Entry::Inline(
                        crate::text::from_json(serde_json::json!({ "bytes": hex }))
                            .map_err(|error| format!("E_FILES: grant {name:?}: {error}"))?,
                    ),
                };
                Ok((name, entry))
            })
            .collect::<Answer<_>>()?;
        Ok(Self {
            entries,
            ..Self::default()
        })
    }

    pub(super) fn read_at(&self, name: &[u8], offset: u64, limit: u64) -> Answer<Option<Vec<u8>>> {
        match self.entry(name) {
            Some(Entry::Inline(value)) => {
                let start = usize::try_from(offset)
                    .unwrap_or(usize::MAX)
                    .min(value.len());
                let limit = usize::try_from(limit).unwrap_or(usize::MAX);
                let count = (value.len() - start).min(limit);
                Ok(Some(value[start..start + count].to_vec()))
            }
            Some(Entry::File(path) | Entry::Update(path)) => {
                match read_range(path, offset, limit) {
                    Ok(data) => Ok(Some(data)),
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
                    Err(error) => Err(format!("E_FILES: {}: {error}", path.display())),
                }
            }
            _ => Ok(None),
        }
    }

    pub(super) fn write(&self, name: &[u8], data: &[u8]) -> Answer<bool> {
        let Some(path) = self.output(name) else {
            return Ok(false);
        };
        atomic_write(path, data, output_permissions(path)?).map_err(file_error)?;
        Ok(true)
    }

    pub(super) fn begin(&mut self, name: &[u8]) -> Answer<bool> {
        if self.staged.contains_key(name) {
            return Ok(false);
        }
        let Some(path) = self.output(name) else {
            return Ok(false);
        };
        output_permissions(path)?;
        let file = AtomicFile::stage(path).map_err(file_error)?;
        self.staged.insert(name.to_vec(), file);
        Ok(true)
    }

    pub(super) fn stage(&mut self, name: &[u8], data: &[u8]) -> Answer<bool> {
        if !self.staged.contains_key(name) && !self.begin(name)? {
            return Ok(false);
        }
        let file = self.staged.get_mut(name).expect("staged output");
        if let Err(error) = file.append(data) {
            self.staged.remove(name);
            return Err(file_error(error));
        }
        Ok(true)
    }

    pub(super) fn commit(&mut self, name: &[u8]) -> Answer<bool> {
        let Some(file) = self.staged.remove(name) else {
            return Ok(false);
        };
        let permissions = output_permissions(file.target())?;
        file.commit(permissions).map_err(file_error)?;
        Ok(true)
    }

    pub(super) fn discard(&mut self, name: &[u8]) -> Answer<bool> {
        let Some(file) = self.staged.remove(name) else {
            return Ok(false);
        };
        file.discard().map_err(file_error)?;
        Ok(true)
    }

    fn output(&self, name: &[u8]) -> Option<&Path> {
        match self.entry(name) {
            Some(Entry::Output(path) | Entry::Update(path)) => Some(path),
            _ => None,
        }
    }

    fn entry(&self, name: &[u8]) -> Option<&Entry> {
        self.entries.get(str::from_utf8(name).ok()?)
    }
}

fn output_permissions(path: &Path) -> Answer<Option<Permissions>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(Some(metadata.permissions())),
        Ok(_) => Err(format!(
            "E_FILES: {}: expected a regular file",
            path.display()
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("E_FILES: {}: {error}", path.display())),
    }
}

fn file_error(error: String) -> String {
    format!("E_FILES: {error}")
}

fn read_range(path: &Path, offset: u64, limit: u64) -> std::io::Result<Vec<u8>> {
    if !fs::metadata(path)?.is_file() {
        return Err(std::io::Error::other("expected a regular file"));
    }
    let mut file = File::open(path)?;
    let mut data = Vec::new();
    // Windows seeks use a signed 64-bit position. Such offsets are past EOF.
    if limit == 0 || offset > i64::MAX as u64 {
        return Ok(data);
    }
    if offset != 0 {
        if offset >= file.metadata()?.len() {
            return Ok(data);
        }
        file.seek(SeekFrom::Start(offset))?;
    }
    file.take(limit).read_to_end(&mut data)?;
    Ok(data)
}
