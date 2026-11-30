use crate::filesystem::{FileLock, atomic_write, containing_directory};
use crate::ir::Answer;
use crate::proof::{Executable, Recording, Run, Storage};
use serde::{Deserialize, Serialize};
use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::path::Path;

const FORMAT: &str = "amber-storage-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot<'a> {
    format: &'a str,
    entries: Storage,
}

pub fn run(program: &Executable, entry: &str, request: Run<'_>, path: &Path) -> Answer<Recording> {
    if request.replay.is_some() {
        return Err("E_STORAGE: --storage and --replay cannot be combined".into());
    }
    update(path, |storage| {
        program.run_with_storage(entry, request, storage)
    })
}

pub fn update(
    path: &Path,
    operation: impl FnOnce(Storage) -> Answer<(Recording, Storage)>,
) -> Answer<Recording> {
    let mut lock = path
        .file_name()
        .ok_or("E_STORAGE: expected a state file path")?
        .to_owned();
    lock.push(".amber-lock");
    let _lock = FileLock::acquire(containing_directory(path).join(lock))?;
    let (snapshot, permissions) = read(path)?;
    let storage = if let Some(bytes) = &snapshot {
        let file: Snapshot = serde_json::from_slice(bytes)
            .map_err(|error| format!("{}: E_STORAGE: {error}", path.display()))?;
        if file.format != FORMAT {
            return Err(format!(
                "{}: E_STORAGE: unknown snapshot format",
                path.display()
            ));
        }
        file.entries
    } else {
        Storage::default()
    };
    let (result, updated) = operation(storage.clone())?;
    if updated != storage {
        if read(path)?.0 != snapshot {
            return Err(format!(
                "{}: E_CONCURRENT: storage changed during execution",
                path.display()
            ));
        }
        let mut bytes = serde_json::to_vec(&Snapshot {
            format: FORMAT,
            entries: updated,
        })
        .map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        atomic_write(path, &bytes, permissions)?;
    }
    Ok(result)
}

fn read(path: &Path) -> Answer<(Option<Vec<u8>>, Option<Permissions>)> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            Ok((Some(crate::read(path)?), Some(metadata.permissions())))
        }
        Ok(_) => Err(format!(
            "{}: E_STORAGE: expected a regular file",
            path.display()
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok((None, None)),
        Err(error) => Err(format!("{}: E_STORAGE: {error}", path.display())),
    }
}
