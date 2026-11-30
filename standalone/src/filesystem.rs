use crate::ir::Answer;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub fn atomic_write(path: &Path, data: &[u8], permissions: Option<Permissions>) -> Answer<()> {
    let mut staged = AtomicFile::create(path, ".amber-write-")?;
    staged.append(data)?;
    staged.commit(permissions)
}

pub(crate) struct AtomicFile {
    target: PathBuf,
    temporary: Option<PathBuf>,
    file: Option<File>,
}

impl AtomicFile {
    #[cfg(any(not(target_family = "wasm"), target_os = "wasi"))]
    pub(crate) fn stage(target: &Path) -> Answer<Self> {
        let nonce = getrandom::u64().map_err(|error| format!("{}: {error}", target.display()))?;
        Self::create(target, &format!(".amber-write-{nonce:016x}-"))
    }

    #[cfg(all(target_family = "wasm", not(target_os = "wasi")))]
    pub(crate) fn stage(target: &Path) -> Answer<Self> {
        Err(format!(
            "{}: filesystem access is unavailable",
            target.display()
        ))
    }

    fn create(target: &Path, prefix: &str) -> Answer<Self> {
        let parent = containing_directory(target);
        for attempt in 0..128 {
            let name = format!("{prefix}{attempt}.tmp");
            if target.file_name().is_some_and(|target| {
                target
                    .as_encoded_bytes()
                    .eq_ignore_ascii_case(name.as_bytes())
            }) {
                continue;
            }
            let temporary = parent.join(name);
            match new_file().open(&temporary) {
                Ok(file) => {
                    return Ok(Self {
                        target: target.to_owned(),
                        temporary: Some(temporary),
                        file: Some(file),
                    });
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("{}: {error}", temporary.display())),
            }
        }
        Err(format!(
            "could not reserve a temporary file in {}",
            parent.display()
        ))
    }

    pub(crate) fn target(&self) -> &Path {
        &self.target
    }

    pub(crate) fn append(&mut self, data: &[u8]) -> Answer<()> {
        self.file
            .as_mut()
            .expect("open stage")
            .write_all(data)
            .map_err(|error| format!("{}: {error}", self.target.display()))
    }

    pub(crate) fn commit(mut self, permissions: Option<Permissions>) -> Answer<()> {
        let file = self.file.take().expect("open stage");
        let result = (|| {
            #[cfg(not(target_os = "wasi"))]
            if let Some(permissions) = permissions {
                file.set_permissions(permissions)?;
            }
            #[cfg(target_os = "wasi")]
            let _ = permissions;
            file.sync_all()
        })();
        drop(file);
        let temporary = self.temporary.as_ref().expect("stage path");
        result
            .and_then(|_| fs::rename(temporary, &self.target))
            .map_err(|error| format!("{}: {error}", self.target.display()))?;
        self.temporary = None;
        Ok(())
    }

    pub(crate) fn discard(mut self) -> Answer<()> {
        drop(self.file.take());
        let temporary = self.temporary.as_ref().expect("stage path");
        fs::remove_file(temporary).map_err(|error| format!("{}: {error}", temporary.display()))?;
        self.temporary = None;
        Ok(())
    }
}

impl Drop for AtomicFile {
    fn drop(&mut self) {
        drop(self.file.take());
        if let Some(temporary) = &self.temporary {
            let _ = fs::remove_file(temporary);
        }
    }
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

pub struct FileLock {
    path: PathBuf,
    owner: String,
    #[cfg(not(target_family = "wasm"))]
    _kernel: fs::File,
}

impl FileLock {
    pub fn project(directory: &Path) -> Answer<Self> {
        Self::acquire(directory.join(".amber-patch.lock"))
    }

    #[cfg(not(target_family = "wasm"))]
    pub fn acquire(path: PathBuf) -> Answer<Self> {
        const NATIVE_OWNER: &str = "amber-lock-v2 native\n";
        let mut kernel_path = path.as_os_str().to_owned();
        kernel_path.push(".native");
        let kernel_path = PathBuf::from(kernel_path);
        let kernel = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&kernel_path)
            .map_err(|error| lock_error(&kernel_path, error))?;
        match kernel.try_lock() {
            Ok(()) => {}
            Err(fs::TryLockError::WouldBlock) => return Err(busy(&path)),
            Err(fs::TryLockError::Error(error)) => return Err(lock_error(&kernel_path, error)),
        }
        // Any native marker left here belongs to a writer that lost the kernel lock.
        // Publishing the initialized marker by hard link leaves no empty-owner window.
        if fs::read(&path).ok().as_deref() == Some(NATIVE_OWNER.as_bytes()) {
            fs::remove_file(&path).map_err(|error| lock_error(&path, error))?;
        }
        let mut staging = kernel_path.into_os_string();
        staging.push(".pending");
        let staging = PathBuf::from(staging);
        if let Err(error) = fs::remove_file(&staging)
            && error.kind() != ErrorKind::NotFound
        {
            return Err(lock_error(&staging, error));
        }
        let mut marker = new_file()
            .open(&staging)
            .map_err(|error| lock_error(&staging, error))?;
        let contents = marker.write_all(NATIVE_OWNER.as_bytes());
        drop(marker);
        let published = contents
            .map_err(|error| lock_error(&staging, error))
            .and_then(|()| {
                fs::hard_link(&staging, &path).map_err(|error| lock_error(&path, error))
            });
        let _ = fs::remove_file(&staging);
        published?;
        Ok(Self {
            path,
            owner: NATIVE_OWNER.into(),
            _kernel: kernel,
        })
    }

    #[cfg(target_family = "wasm")]
    pub fn acquire(path: PathBuf) -> Answer<Self> {
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let owner = format!("amber-lock-v2 wasi started={started}\n");
        let mut file = new_file()
            .open(&path)
            .map_err(|error| lock_error(&path, error))?;
        if let Err(error) = file.write_all(owner.as_bytes()) {
            drop(file);
            let _ = fs::remove_file(&path);
            return Err(lock_error(&path, error));
        }
        Ok(Self { path, owner })
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if fs::read(&self.path).ok().as_deref() == Some(self.owner.as_bytes()) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn lock_error(path: &Path, error: std::io::Error) -> String {
    if error.kind() == ErrorKind::AlreadyExists {
        return busy(path);
    }
    format!("{}: {error}", path.display())
}

fn busy(path: &Path) -> String {
    let owner = fs::read_to_string(path).ok().and_then(|value| {
        value
            .strip_prefix("amber-lock-v2 ")
            .map(|value| value.trim().to_owned())
    });
    let owner = owner.map_or(String::new(), |value| format!(" ({value})"));
    format!(
        "E_CONCURRENT: write lock already exists at {}{owner}",
        path.display()
    )
}
