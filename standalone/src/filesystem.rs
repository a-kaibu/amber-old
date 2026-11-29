use crate::ir::Answer;
use std::fs::{self, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub fn atomic_write(path: &Path, data: &[u8], permissions: Option<Permissions>) -> Answer<()> {
    let parent = containing_directory(path);
    for attempt in 0..128 {
        let temporary = parent.join(format!(".amber-write-{attempt}.tmp"));
        let mut file = match new_file().open(&temporary) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("{}: {error}", temporary.display())),
        };
        let result = (|| {
            file.write_all(data)?;
            #[cfg(not(target_os = "wasi"))]
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            #[cfg(target_os = "wasi")]
            let _ = permissions;
            file.sync_all()
        })();
        drop(file);
        if let Err(error) = result.and_then(|_| fs::rename(&temporary, path)) {
            let _ = fs::remove_file(&temporary);
            return Err(format!("{}: {error}", path.display()));
        }
        return Ok(());
    }
    Err(format!(
        "could not reserve a temporary file in {}",
        parent.display()
    ))
}

pub fn new_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

pub fn containing_directory(path: &Path) -> &Path {
    path.parent()
        .filter(|part| !part.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub struct FileLock(PathBuf);

impl FileLock {
    pub fn project(directory: &Path) -> Answer<Self> {
        Self::acquire(directory.join(".amber-patch.lock"))
    }

    pub fn acquire(path: PathBuf) -> Answer<Self> {
        match new_file().open(&path) {
            Ok(_) => Ok(Self(path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(format!(
                "E_CONCURRENT: write lock already exists at {}",
                path.display()
            )),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
