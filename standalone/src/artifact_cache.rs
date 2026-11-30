use crate::filesystem::atomic_write;
use crate::ir::Answer;
use crate::seed;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

const FORMAT: &[u8] = b"amber-artifact-cache-v1";

pub struct Cache<'a> {
    directory: &'a Path,
    target: &'a str,
    program: &'a [u8],
    explicit_aot: bool,
    entry: Option<&'a str>,
    compiler: [u8; 32],
}

pub enum Build {
    Ready(Vec<u8>),
    Unsupported(String),
}

impl<'a> Cache<'a> {
    pub fn new(
        directory: &'a Path,
        target: &'a str,
        program: &'a [u8],
        explicit_aot: bool,
        entry: Option<&'a str>,
    ) -> Answer<Self> {
        Ok(Self {
            directory,
            target,
            program,
            explicit_aot,
            entry,
            compiler: Sha256::digest(seed::embedded()?).into(),
        })
    }

    fn entry(&self, template: Option<[u8; 32]>) -> PathBuf {
        let mut key = Sha256::new();
        for value in [
            FORMAT,
            env!("AMBER_CODEGEN_ID").as_bytes(),
            &self.compiler,
            self.target.as_bytes(),
            self.program,
        ] {
            field(&mut key, value);
        }
        if let Some(template) = template {
            key.update(b"linked");
            key.update(template);
        } else {
            key.update(b"direct");
            key.update([u8::from(self.explicit_aot)]);
            field(&mut key, self.entry.unwrap_or("").as_bytes());
        }
        self.directory
            .join(format!("{:x}.artifact", key.finalize()))
    }

    pub fn build(
        &self,
        template: Option<[u8; 32]>,
        generate: impl FnOnce() -> Answer<Vec<u8>>,
    ) -> Answer<Build> {
        self.with_entry(&self.entry(template), generate)
    }

    pub(crate) fn object(
        &self,
        encoder: &str,
        inputs: &[&[u8]],
        generate: impl FnOnce() -> Answer<Vec<u8>>,
    ) -> Answer<Vec<u8>> {
        let mut key = Sha256::new();
        for value in [
            b"amber-object-v1".as_slice(),
            env!("AMBER_CODEGEN_ID").as_bytes(),
            &self.compiler,
            encoder.as_bytes(),
        ]
        .into_iter()
        .chain(inputs.iter().copied())
        {
            field(&mut key, value);
        }
        let path = self.directory.join(format!("{:x}.object", key.finalize()));
        match self.with_entry(&path, generate)? {
            Build::Ready(bytes) => Ok(bytes),
            Build::Unsupported(error) => Err(error),
        }
    }

    fn with_entry(&self, path: &Path, generate: impl FnOnce() -> Answer<Vec<u8>>) -> Answer<Build> {
        match fs::read(path) {
            Ok(cached) => {
                if let Some((recorded, artifact)) = cached.split_at_checked(32)
                    && recorded == &checksum(path, artifact)[..]
                {
                    return Ok(Build::Ready(artifact.to_vec()));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("E_ARTIFACT_CACHE: {}: {error}", path.display())),
        }
        let artifact = match generate() {
            Ok(artifact) => artifact,
            Err(error) => return Ok(Build::Unsupported(error)),
        };
        fs::create_dir_all(self.directory)
            .map_err(|error| format!("E_ARTIFACT_CACHE: {}: {error}", self.directory.display()))?;
        let mut record = checksum(path, &artifact).to_vec();
        record.extend_from_slice(&artifact);
        atomic_write(path, &record, None)?;
        Ok(Build::Ready(artifact))
    }
}

fn field(key: &mut Sha256, bytes: &[u8]) {
    key.update((bytes.len() as u64).to_le_bytes());
    key.update(bytes);
}

fn checksum(path: &Path, artifact: &[u8]) -> sha2::digest::Output<Sha256> {
    let mut hash = Sha256::new();
    field(
        &mut hash,
        path.file_name()
            .expect("cache entry name")
            .as_encoded_bytes(),
    );
    hash.update(artifact);
    hash.finalize()
}

impl From<Answer<Vec<u8>>> for Build {
    fn from(result: Answer<Vec<u8>>) -> Self {
        match result {
            Ok(artifact) => Self::Ready(artifact),
            Err(error) => Self::Unsupported(error),
        }
    }
}
