use super::{Executable, Function, Json, Outcome, Target};
use crate::filesystem::atomic_write;
use crate::ir::Answer;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub(super) struct Cache<'a> {
    directory: &'a Path,
    compiler: [u8; 32],
}

impl<'a> Cache<'a> {
    pub(super) fn new(directory: &'a Path) -> Answer<Self> {
        fs::create_dir_all(directory)
            .map_err(|error| format!("E_TEST_CACHE: {}: {error}", directory.display()))?;
        Ok(Self {
            directory,
            compiler: Sha256::digest(crate::seed::embedded()?).into(),
        })
    }

    pub(super) fn run(
        &self,
        executable: &Executable,
        target: &Target,
        iterations: u32,
    ) -> Answer<Outcome> {
        let key = self.key(executable, target)?;
        let path = self.directory.join(format!("{key:x}.test"));
        match fs::read(&path) {
            Ok(record) => {
                if let Some((digest, payload)) = record.split_at_checked(32)
                    && digest == &checksum(&key, payload)[..]
                    && let Ok(outcome) = serde_json::from_slice::<Outcome>(payload)
                    && outcome.name == target.name
                    && outcome.kind == target.kind
                {
                    return Ok(outcome);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("E_TEST_CACHE: {}: {error}", path.display())),
        }
        let outcome = executable.run_test(target, iterations)?;
        let payload = json_bytes(&outcome)?;
        let mut record = checksum(&key, &payload).to_vec();
        record.extend_from_slice(&payload);
        atomic_write(&path, &record, None)?;
        Ok(outcome)
    }

    fn key(
        &self,
        executable: &Executable,
        target: &Target,
    ) -> Answer<sha2::digest::Output<Sha256>> {
        let mut hash = Sha256::new();
        hash.update(b"amber-test-cache-v1");
        field(&mut hash, env!("AMBER_CODEGEN_ID").as_bytes());
        field(&mut hash, &self.compiler);
        field(&mut hash, &json_bytes(target)?);
        let root = if target.kind == "simulation" {
            Some(executable.entry(&target.name)?)
        } else {
            target.function.as_ref()
        };
        if let Some(root) = root {
            field(&mut hash, &json_bytes(root)?);
            let mut names = BTreeSet::new();
            dependencies(root, &mut names);
            let mut functions = BTreeMap::new();
            while let Some(name) = names.pop_first() {
                if functions.contains_key(name) {
                    continue;
                }
                let function = executable.0.functions.get(name).and_then(Option::as_ref);
                functions.insert(name, function);
                if let Some(function) = function {
                    dependencies(function, &mut names);
                }
            }
            for (name, function) in functions {
                field(&mut hash, name.as_bytes());
                field(&mut hash, &json_bytes(&function)?);
            }
        }
        Ok(hash.finalize())
    }
}

fn dependencies<'a>(function: &'a Function, names: &mut BTreeSet<&'a str>) {
    calls(&function.requires, names);
    for instruction in &function.body {
        calls(instruction, names);
    }
    if let Some(foreign) = &function.foreign {
        calls(&foreign.ensures, names);
        names.extend(foreign.provider.as_deref());
    }
}

fn calls<'a>(value: &'a Json, names: &mut BTreeSet<&'a str>) {
    if let Some(values) = value.as_array() {
        if let [op, name, ..] = values.as_slice()
            && op.as_str() == Some("call")
            && let Some(name) = name.as_str()
        {
            names.insert(name);
        }
        for value in values {
            calls(value, names);
        }
    }
}

fn field(hash: &mut Sha256, input: &[u8]) {
    hash.update((input.len() as u64).to_le_bytes());
    hash.update(input);
}

fn checksum(key: &[u8], payload: &[u8]) -> sha2::digest::Output<Sha256> {
    let mut hash = Sha256::new();
    hash.update(key);
    hash.update(payload);
    hash.finalize()
}

fn json_bytes(input: &impl Serialize) -> Answer<Vec<u8>> {
    serde_json::to_vec(input).map_err(|error| error.to_string())
}
