use crate::ir::{Answer, ApplicationEntry, Program};
use crate::proof::{Executable, FaultPlan, Run};
use crate::{compile, no_solver, project, seed, storage};
use serde::Deserialize;
use serde_json::Value as Json;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8] = b"amber-application-v1\n";

pub enum Image {
    Basic(Program),
    Verified(Executable),
}

pub struct Execution {
    pub output: Vec<u8>,
    pub success: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    function: String,
    args: Option<Vec<Json>>,
    seed: Option<u32>,
    #[serde(default)]
    trace: bool,
    faults: Option<Json>,
}

pub fn encode(verified: bool, bytes: &[u8]) -> Vec<u8> {
    let format = if verified {
        b"verified\n".as_slice()
    } else {
        b"basic\n".as_slice()
    };
    let mut image = Vec::with_capacity(MAGIC.len() + format.len() + bytes.len());
    image.extend_from_slice(MAGIC);
    image.extend_from_slice(format);
    image.extend_from_slice(bytes);
    image
}

pub fn is_application(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

impl Image {
    pub fn read(bytes: &[u8]) -> Answer<Self> {
        let body = bytes
            .strip_prefix(MAGIC)
            .ok_or("expected an Amber application image")?;
        if let Some(verified) = body.strip_prefix(b"verified\n") {
            return Ok(Self::Verified(Executable::read(verified)?));
        }
        if let Some(basic) = body.strip_prefix(b"basic\n") {
            return Ok(Self::Basic(Program::read(basic)?));
        }
        Err("unknown Amber application image kind".into())
    }

    fn needs_input(&self) -> Answer<bool> {
        match self {
            Self::Basic(program) => Ok(matches!(
                program.application_entry()?,
                ApplicationEntry::Text
            )),
            Self::Verified(program) => Ok(program.status_entry().is_none()),
        }
    }

    pub fn execute(&self, input: &[u8]) -> Answer<Execution> {
        self.execute_at(input, None)
    }

    fn execute_at(&self, input: &[u8], storage: Option<&Path>) -> Answer<Execution> {
        match self {
            Self::Basic(_) if storage.is_some() => {
                Err("E_STORAGE: persistent storage requires a verified application".into())
            }
            Self::Basic(program) => match program.application_entry()? {
                ApplicationEntry::Status => Ok(status(program.status_entry()?)),
                ApplicationEntry::Text => Ok(Execution {
                    output: program.text_entry("a_main", &[input], &mut no_solver)?,
                    success: true,
                }),
            },
            Self::Verified(program) => run_verified(program, input, storage),
        }
    }
}

fn run_verified(program: &Executable, input: &[u8], storage: Option<&Path>) -> Answer<Execution> {
    let run = |entry, request| match storage {
        Some(path) => storage::run(program, entry, request, path),
        None => program.run(entry, request),
    };
    if let Some(entry) = program.status_entry() {
        let result = run(
            entry,
            Run {
                args: Vec::new(),
                seed: 1,
                faults: FaultPlan::default(),
                replay: None,
            },
        )?;
        return Ok(status(
            result
                .result()
                .as_bool()
                .ok_or("expected a Bool application status")?,
        ));
    }
    let request: Request = serde_json::from_slice(input)
        .map_err(|error| format!("E_INPUT: invalid application request: {error}"))?;
    let output = run(
        &request.function,
        Run {
            args: request.args.unwrap_or_default(),
            seed: request.seed.unwrap_or(1),
            faults: request
                .faults
                .map(FaultPlan::parse)
                .transpose()?
                .unwrap_or_default(),
            replay: None,
        },
    )?;
    let result = if request.trace {
        serde_json::to_vec(&output)
    } else {
        serde_json::to_vec(output.result())
    };
    let mut output = result.map_err(|error| error.to_string())?;
    output.push(b'\n');
    Ok(Execution {
        output,
        success: true,
    })
}

fn status(success: bool) -> Execution {
    Execution {
        output: Vec::new(),
        success,
    }
}

pub fn installed(bytes: &[u8]) -> Answer<bool> {
    let args = std::env::args_os()
        .skip(1)
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    let storage = match args.as_slice() {
        [] => None,
        [flag, path] if flag == Path::new("--storage") => Some(path.as_path()),
        _ => return Err("usage: APPLICATION [--storage FILE]".into()),
    };
    run(Image::read(bytes)?, storage)
}

pub fn run_project(path: &Path, storage: Option<&Path>) -> Answer<bool> {
    let compiler = seed::compiler()?;
    let source = project::verification_source(path)?;
    let image = if project::is_verified(&compiler, &source)? {
        Image::Verified(Executable::load(&compiler, &source)?)
    } else {
        Image::Basic(Program::read(&compile(&compiler, &source)?)?)
    };
    run(image, storage)
}

fn run(program: Image, storage: Option<&Path>) -> Answer<bool> {
    let mut input = Vec::new();
    if program.needs_input()? {
        io::stdin()
            .read_to_end(&mut input)
            .map_err(|error| error.to_string())?;
    }
    let result = if storage.is_some() {
        program.execute_at(&input, storage)?
    } else {
        program.execute(&input)?
    };
    io::stdout()
        .write_all(&result.output)
        .map_err(|error| error.to_string())?;
    Ok(result.success)
}
