use crate::ir::Answer;
use crate::{checked_source, project, read};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub struct File {
    pub path: PathBuf,
    pub source: String,
    pub bom_bytes: usize,
}

pub fn hash(directory: &Path) -> Answer<()> {
    let (digest, _) = load(directory, &read)?;
    println!("{digest}");
    Ok(())
}

pub fn locked(
    project: &Path,
    packages: &BTreeMap<String, String>,
    read: &impl Fn(&Path) -> Answer<Vec<u8>>,
) -> Answer<Vec<File>> {
    if packages.is_empty() {
        return Ok(Vec::new());
    }
    let vendor = project.join("vendor");
    directory(&vendor)?;
    let mut files = Vec::new();
    for (name, expected) in packages {
        if !project::identifier(name) {
            return Err(format!("E_PACKAGE: invalid package name {name}"));
        }
        let fingerprint = expected.strip_prefix("sha256:").unwrap_or_default();
        if fingerprint.len() != 64
            || !fingerprint
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(format!("E_PACKAGE: invalid SHA-256 fingerprint for {name}"));
        }
        let (actual, sources) = load(&vendor.join(name), read)?;
        if actual != *expected {
            return Err(format!(
                "E_PACKAGE: package {name} differs from its lock (expected {expected}, found {actual})"
            ));
        }
        files.extend(sources);
    }
    Ok(files)
}

fn directory(path: &Path) -> Answer<()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("E_PACKAGE: {}: {error}", path.display()))?;
    if !metadata.is_dir() {
        return Err(format!(
            "E_PACKAGE: {} must be a regular directory",
            path.display()
        ));
    }
    Ok(())
}

fn load(path: &Path, read: &impl Fn(&Path) -> Answer<Vec<u8>>) -> Answer<(String, Vec<File>)> {
    directory(path)?;
    let entries =
        fs::read_dir(path).map_err(|error| format!("E_PACKAGE: {}: {error}", path.display()))?;
    let mut modules = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("E_PACKAGE: {}: {error}", path.display()))?;
        let source = entry.path();
        if source
            .extension()
            .is_none_or(|extension| extension != "amber")
            || project::is_test(&source)
        {
            continue;
        }
        if !entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_file()
        {
            return Err(format!(
                "E_PACKAGE: {} must be a regular file",
                source.display()
            ));
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "E_PACKAGE: source filename is not UTF-8")?;
        modules.insert(name, source);
    }
    if modules.is_empty() {
        return Err(format!("E_PACKAGE: no Amber modules in {}", path.display()));
    }
    let mut digest = Sha256::new();
    digest.update(b"amber-package-v1\0");
    let mut files = Vec::with_capacity(modules.len());
    for (name, path) in modules {
        let raw = read(&path)?;
        let bytes = checked_source(&raw)
            .map_err(|error| format!("E_PACKAGE: {}: {error}", path.display()))?;
        let bom_bytes = raw.len() - bytes.len();
        let source = str::from_utf8(bytes)
            .expect("checked UTF-8")
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        for part in [name.as_bytes(), source.as_bytes()] {
            digest.update((part.len() as u64).to_le_bytes());
            digest.update(part);
        }
        files.push(File {
            path,
            source,
            bom_bytes,
        });
    }
    Ok((format!("sha256:{:x}", digest.finalize()), files))
}
