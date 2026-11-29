use crate::filesystem::{atomic_write, containing_directory, new_file};
use crate::ir::{Answer, Program};
use crate::{checked_source, gate, no_solver, project, read, seed};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    function: String,
    expected_body_hash: String,
    body: String,
}

struct Span {
    range: Range<usize>,
    hash: String,
}

type Inputs = BTreeMap<PathBuf, Vec<u8>>;

pub fn run(project: &Path, options: &[PathBuf]) -> Answer<()> {
    let compiler = seed::compiler()?;
    if let [option, function] = options
        && option == Path::new("--body-hash")
    {
        let name = function
            .to_str()
            .filter(|name| project::qualified_name(name))
            .ok_or("E_PATCH: expected a function name")?;
        let inputs = capture(project)?;
        let (_, body) = locate(&compiler, &inputs, name)?;
        println!("{}", json!({"function": name, "body_hash": body.hash}));
        return Ok(());
    }
    let [file, options @ ..] = options else {
        return Err(
            "usage: amber-standalone patch PROJECT CANDIDATE --baseline FILE [--write]".into(),
        );
    };
    let mut baseline = None;
    let mut write = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        match option.to_str() {
            Some("--baseline") => baseline = options.next().map(PathBuf::as_path),
            Some("--write") => write = true,
            _ => return Err(format!("unknown patch option {}", option.display())),
        }
    }
    let baseline = baseline.ok_or("E_PATCH: --baseline is required")?;
    let candidate: Candidate =
        serde_json::from_slice(&read(file)?).map_err(|error| format!("E_PATCH: {error}"))?;
    if !project::qualified_name(&candidate.function)
        || candidate.expected_body_hash.len() != 64
        || !candidate
            .expected_body_hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        || candidate.body.is_empty()
    {
        return Err("E_PATCH: expected function, expected_body_hash and body".into());
    }
    let _lock = write.then(|| Lock::acquire(project)).transpose()?;
    let approved = read(baseline)?;
    let inputs = capture(project)?;
    let (target, body) = locate(&compiler, &inputs, &candidate.function)?;
    if body.hash != candidate.expected_body_hash {
        return Err(format!(
            "E_STALE_PATCH: body changed for {} (actual_body_hash {})",
            candidate.function, body.hash
        ));
    }
    checked_source(candidate.body.as_bytes())?;
    let original = &inputs[target];
    let content = checked_source(original)?;
    let mut replacement = candidate.body.replace("\r\n", "\n").replace('\r', "\n");
    if content.windows(2).any(|bytes| bytes == b"\r\n") {
        replacement = replacement.replace('\n', "\r\n");
    }
    let replacement = checked_source(replacement.as_bytes())?;
    let reply = compiler.text_entry("a_patch_body", &[replacement, b""], &mut no_solver)?;
    let next = span(&reply, replacement)?;
    let prefix = original.len() - content.len();
    let mut updated = original[..prefix + body.range.start].to_vec();
    updated.extend_from_slice(&replacement[next.range]);
    updated.extend_from_slice(&content[body.range.end..]);

    let test_source = project::pack(project, true, &|path| {
        if path == target {
            return Ok(updated.clone());
        }
        inputs
            .get(path)
            .cloned()
            .ok_or("E_CONCURRENT: project inputs changed while validating the patch".into())
    })?;
    gate::validate(&compiler, &test_source, &approved)?;
    if capture(project)? != inputs || read(baseline)? != approved {
        return Err("E_CONCURRENT: project inputs changed while validating the patch".into());
    }
    if write {
        let metadata = fs::symlink_metadata(target)
            .map_err(|error| format!("{}: {error}", target.display()))?;
        if !metadata.is_file() {
            return Err("E_PATCH: expected a regular implementation file".into());
        }
        atomic_write(target, &updated, Some(metadata.permissions()))?;
    }
    println!(
        "{}",
        json!({"function": candidate.function, "written": write, "body_hash": next.hash})
    );
    Ok(())
}

fn capture(project: &Path) -> Answer<Inputs> {
    let inputs = std::cell::RefCell::new(BTreeMap::new());
    project::pack(project, true, &|path| {
        let data = read(path)?;
        inputs.borrow_mut().insert(path.to_owned(), data.clone());
        Ok(data)
    })?;
    Ok(inputs.into_inner())
}

fn locate<'a>(compiler: &Program, inputs: &'a Inputs, name: &str) -> Answer<(&'a Path, Span)> {
    let mut matching = None;
    for (path, source) in inputs {
        if path
            .extension()
            .is_none_or(|extension| extension != "amber")
            || project::is_test(path)
        {
            continue;
        }
        let source = checked_source(source)?;
        let answer =
            compiler.text_entry("a_patch_body", &[source, name.as_bytes()], &mut no_solver)?;
        if !answer.is_empty() {
            if matching.is_some() {
                return Err(format!(
                    "E_PATCH: qualify ambiguous function {name} with the module name"
                ));
            }
            matching = Some((path.as_path(), span(&answer, source)?));
        }
    }
    matching.ok_or_else(|| format!("E_PATCH: unknown patch target {name}"))
}

fn span(reply: &[u8], source: &[u8]) -> Answer<Span> {
    let reply = std::str::from_utf8(reply).map_err(|_| "E_PATCH: invalid body span")?;
    let mut fields = reply.splitn(3, '\n');
    let error = "E_PATCH: compiler returned an invalid body span";
    let start: usize = fields
        .next()
        .and_then(|start| start.parse().ok())
        .ok_or(error)?;
    let end: usize = fields
        .next()
        .and_then(|end| end.parse().ok())
        .ok_or(error)?;
    let canonical = fields.next().ok_or(error)?;
    if start >= end || source.get(start..end).is_none() {
        return Err(error.into());
    }
    Ok(Span {
        range: start..end,
        hash: format!("{:x}", Sha256::digest(canonical)),
    })
}

struct Lock(PathBuf);

impl Lock {
    fn acquire(project: &Path) -> Answer<Self> {
        let metadata = fs::symlink_metadata(project)
            .map_err(|error| format!("{}: {error}", project.display()))?;
        let parent = if metadata.is_dir() {
            project
        } else if metadata.is_file() {
            containing_directory(project)
        } else {
            return Err(
                "E_PATCH: expected a regular implementation file or project directory".into(),
            );
        };
        let path = parent.join(".amber-patch.lock");
        match new_file().open(&path) {
            Ok(_) => Ok(Self(path)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(format!(
                "E_CONCURRENT: patch lock already exists at {}",
                path.display()
            )),
            Err(error) => Err(format!("{}: {error}", path.display())),
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
