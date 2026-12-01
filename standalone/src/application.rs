use crate::ir::{Answer, ApplicationEntry, Program};
use crate::proof::{Clock, EffectSources, Executable, FaultPlan, Random, Recording, Run};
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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Options<'a> {
    pub(crate) storage: Option<&'a Path>,
    pub(crate) replay: Option<&'a Path>,
    pub(crate) sources: EffectSources<'a>,
}

impl<'a> Options<'a> {
    pub fn parse(arguments: &'a [PathBuf]) -> Answer<Self> {
        let mut options = Self::default();
        let mut arguments = arguments.iter();
        while let Some(argument) = arguments.next() {
            if argument == Path::new("--storage") && options.storage.is_none() {
                options.storage = Some(arguments.next().ok_or("missing --storage file")?.as_path());
            } else if argument == Path::new("--replay") && options.replay.is_none() {
                options.replay = Some(arguments.next().ok_or("missing --replay file")?.as_path());
            } else if argument == Path::new("--network") && options.sources.udp.is_none() {
                options.sources.udp =
                    Some(arguments.next().ok_or("missing --network file")?.as_path());
            } else if argument == Path::new("--tcp") && options.sources.tcp.is_none() {
                options.sources.tcp =
                    Some(arguments.next().ok_or("missing --tcp manifest")?.as_path());
            } else if argument == Path::new("--files") && options.sources.files.is_none() {
                options.sources.files = Some(
                    arguments
                        .next()
                        .ok_or("missing --files manifest")?
                        .as_path(),
                );
            } else if argument == Path::new("--wall-clock")
                && options.sources.clock == Clock::Simulated
            {
                options.sources.clock = Clock::Wall;
            } else if argument == Path::new("--system-random")
                && options.sources.random == Random::Simulated
            {
                options.sources.random = Random::System;
            } else if argument == Path::new("--record-entropy") && !options.sources.record_entropy {
                options.sources.record_entropy = true;
            } else {
                return Err(format!(
                    "unexpected application option {}",
                    argument.display()
                ));
            }
        }
        if options.sources.record_entropy && options.sources.random != Random::System {
            return Err("--record-entropy requires --system-random".into());
        }
        Ok(options)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) function: String,
    pub(crate) args: Option<Vec<Json>>,
    pub(crate) seed: Option<u32>,
    #[serde(default)]
    pub(crate) trace: bool,
    pub(crate) faults: Option<Json>,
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
        self.execute_at(input, Options::default())
    }

    fn execute_at(&self, input: &[u8], options: Options<'_>) -> Answer<Execution> {
        match self {
            Self::Basic(_) if options != Options::default() => {
                Err("E_EFFECT: runtime adapters require a verified application".into())
            }
            Self::Basic(program) => match program.application_entry()? {
                ApplicationEntry::Status => Ok(status(program.status_entry()?)),
                ApplicationEntry::Text => Ok(Execution {
                    output: program.text_entry("a_main", &[input], &mut no_solver)?,
                    success: true,
                }),
            },
            Self::Verified(program) => run_verified(program, input, options),
        }
    }
}

fn run_verified(program: &Executable, input: &[u8], options: Options<'_>) -> Answer<Execution> {
    let replay = options
        .replay
        .map(|path| Recording::parse(&crate::read(path)?))
        .transpose()?;
    let replay = replay.as_ref();
    let run = |entry, request| match options.storage {
        Some(path) => storage::run(program, entry, request, path),
        None => program.run(entry, request),
    };
    if let Some(entry) = program.status_entry() {
        let result = run(
            entry,
            Run {
                args: Vec::new(),
                seed: replay.map_or(1, |recording| recording.seed),
                faults: replay
                    .map_or_else(FaultPlan::default, |recording| recording.faults.clone()),
                replay,
                sources: options.sources,
                trace: false,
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
            seed: request
                .seed
                .or_else(|| replay.map(|recording| recording.seed))
                .unwrap_or(1),
            faults: request
                .faults
                .map(FaultPlan::parse)
                .transpose()?
                .or_else(|| replay.map(|recording| recording.faults.clone()))
                .unwrap_or_default(),
            replay,
            sources: options.sources,
            trace: request.trace,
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
    run(Image::read(bytes)?, Options::parse(&args)?)
}

pub fn run_project(path: &Path, options: Options<'_>) -> Answer<bool> {
    let compiler = seed::compiler()?;
    let source = project::verification_source(path)?;
    let image = if project::is_verified(&compiler, &source)? {
        Image::Verified(Executable::load(&compiler, &source)?)
    } else {
        Image::Basic(Program::read(&compile(&compiler, &source)?)?)
    };
    run(image, options)
}

pub fn run_ir(bytes: &[u8], options: Options<'_>) -> Answer<bool> {
    let image = if is_application(bytes) {
        Image::read(bytes)?
    } else if bytes.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{') {
        Image::Verified(Executable::read(bytes)?)
    } else {
        Image::Basic(Program::read(bytes)?)
    };
    run(image, options)
}

fn run(program: Image, options: Options<'_>) -> Answer<bool> {
    let mut input = Vec::new();
    if program.needs_input()? {
        io::stdin()
            .read_to_end(&mut input)
            .map_err(|error| error.to_string())?;
    }
    let result = if options != Options::default() {
        program.execute_at(&input, options)?
    } else {
        program.execute(&input)?
    };
    io::stdout()
        .write_all(&result.output)
        .map_err(|error| error.to_string())?;
    Ok(result.success)
}
