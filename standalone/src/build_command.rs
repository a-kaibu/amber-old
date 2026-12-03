use crate::application::Image;
use crate::artifact_cache::{Build, Cache};
use crate::filesystem::{atomic_write, containing_directory};
use crate::ir::{Answer, Program};
use crate::proof::Executable;
use crate::{application, compile, mark_executable, project, read, seed};
use sha2::{Digest, Sha256};
use std::cell::OnceCell;
use std::env::consts::{ARCH, OS};
use std::fs;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: amber-standalone build PROJECT [--target TARGET ...] [-o OUTPUT | --out-dir DIR] [--cache DIRECTORY] [--artifact-cache DIRECTORY] [--aot [--entry FUNCTION]] [--runtime-template FILE | --runtime-dir DIR]";

pub fn run(options: &[PathBuf]) -> Answer<()> {
    let mut source = None;
    let mut output = None;
    let mut out_dir = None;
    let mut targets = Vec::new();
    let mut template = None;
    let mut runtime_dir = None;
    let mut cache = None;
    let mut artifact_cache = None;
    let mut aot_only = false;
    let mut entry = None;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        if option == Path::new("--target") {
            targets.push(
                options
                    .next()
                    .and_then(|value| value.to_str())
                    .map(|value| {
                        if value == "wasm32-wasi" {
                            "wasm32-wasip3"
                        } else {
                            value
                        }
                    })
                    .ok_or("missing build target")?,
            );
        } else if option == Path::new("-o") && output.is_none() {
            output = Some(options.next().ok_or("missing build output path")?.as_path());
        } else if option == Path::new("--out-dir") && out_dir.is_none() {
            out_dir = Some(
                options
                    .next()
                    .ok_or("missing build output directory")?
                    .as_path(),
            );
        } else if option == Path::new("--runtime-template") && template.is_none() {
            template = Some(
                options
                    .next()
                    .ok_or("missing runtime template path")?
                    .as_path(),
            );
        } else if option == Path::new("--runtime-dir") && runtime_dir.is_none() {
            runtime_dir = Some(options.next().ok_or("missing runtime directory")?.as_path());
        } else if option == Path::new("--cache") && cache.is_none() {
            cache = Some(
                options
                    .next()
                    .ok_or("missing proof cache directory")?
                    .as_path(),
            );
        } else if option == Path::new("--artifact-cache") && artifact_cache.is_none() {
            artifact_cache = Some(
                options
                    .next()
                    .ok_or("missing artifact cache directory")?
                    .as_path(),
            );
        } else if option == Path::new("--aot") {
            aot_only = true;
        } else if option == Path::new("--entry") && entry.is_none() {
            entry = Some(
                options
                    .next()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty() && !name.starts_with('-'))
                    .ok_or("missing entry function")?,
            );
        } else if !option.to_string_lossy().starts_with('-') && source.is_none() {
            source = Some(option.as_path());
        } else {
            return Err(format!("unexpected build argument {}", option.display()));
        }
    }
    let source = source.ok_or(USAGE)?;
    let default_target = if ARCH == "wasm32" {
        "wasm32-wasip3".to_owned()
    } else {
        format!("{ARCH}-{OS}")
    };
    if targets.is_empty() {
        targets.push(default_target.as_str());
    }
    if output.is_some() && out_dir.is_some() {
        return Err("-o and --out-dir are mutually exclusive".into());
    }
    if targets.len() > 1 && out_dir.is_none() {
        return Err("building multiple targets requires --out-dir".into());
    }
    if targets.len() > 1 && template.is_some() {
        return Err("use --runtime-dir for a set of runtime templates".into());
    }
    if aot_only && template.is_some() {
        return Err("--aot and --runtime-template are mutually exclusive".into());
    }
    if entry.is_some() && !aot_only {
        return Err("--entry requires --aot".into());
    }
    if template.is_some() && runtime_dir.is_some() {
        return Err("--runtime-template and --runtime-dir are mutually exclusive".into());
    }
    let mut jobs = Vec::new();
    for target in targets {
        if jobs.iter().any(|job: &Job| job.target == target) {
            return Err(format!("duplicate build target {target}"));
        }
        let runtime = seed::template_name(target)?;
        let output = if let Some(directory) = out_dir {
            directory.join(runtime)
        } else if let Some(output) = output {
            output.to_owned()
        } else {
            let mut path = PathBuf::from("build/amber-program");
            if let Some(extension) = Path::new(runtime).extension() {
                path.set_extension(extension);
            }
            path
        };
        jobs.push(Job { target, output });
    }

    let compiler = seed::compiler()?;
    let source = project::verification_source(source)?;
    let verified = project::is_verified(&compiler, &source)?;
    if entry.is_some() && !verified {
        return Err("--entry requires a verified project".into());
    }
    let program = if verified {
        Executable::emit_project(&compiler, &source, cache)?
    } else {
        compile(&compiler, &source)?
    };
    let artifact_cache = artifact_cache
        .map(|directory| seed::compiler_identity().map(|identity| (directory, identity)))
        .transpose()?;
    let codegen = Codegen {
        verified,
        program: &program,
        host: &default_target,
        template,
        runtime_dir,
        artifact_cache,
        aot_only,
        entry,
    };
    let artifacts = codegen.all(&compiler, &jobs)?;
    for (job, artifact) in jobs.into_iter().zip(artifacts) {
        let parent = containing_directory(&job.output);
        fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        atomic_write(&job.output, &artifact, None)?;
        if job.target.ends_with("-linux") || job.target.ends_with("-macos") {
            mark_executable(&job.output)?;
        }
    }
    Ok(())
}

struct Job<'a> {
    target: &'a str,
    output: PathBuf,
}

struct Codegen<'a> {
    verified: bool,
    program: &'a [u8],
    host: &'a str,
    template: Option<&'a Path>,
    runtime_dir: Option<&'a Path>,
    artifact_cache: Option<(&'a Path, [u8; 32])>,
    aot_only: bool,
    entry: Option<&'a str>,
}

impl Codegen<'_> {
    fn image(&self) -> Answer<Image> {
        if self.verified {
            Ok(Image::Verified(Executable::read(self.program)?))
        } else {
            let executable = Program::read(self.program)?;
            executable.application_entry()?;
            Ok(Image::Basic(executable))
        }
    }

    fn all(&self, compiler: &Program, jobs: &[Job<'_>]) -> Answer<Vec<Vec<u8>>> {
        #[cfg(not(target_family = "wasm"))]
        if jobs.len() > 1 {
            let workers = std::thread::available_parallelism().map_or(1, usize::from);
            if workers > 1 {
                return self.parallel(jobs, workers);
            }
        }
        let image = OnceCell::new();
        jobs.iter()
            .map(|job| self.generate(job.target, Some(compiler), &image))
            .collect()
    }

    #[cfg(not(target_family = "wasm"))]
    fn parallel(&self, jobs: &[Job<'_>], workers: usize) -> Answer<Vec<Vec<u8>>> {
        let mut output = Vec::with_capacity(jobs.len());
        for batch in jobs.chunks(workers) {
            std::thread::scope(|scope| {
                let mut tasks = Vec::with_capacity(batch.len());
                for job in batch {
                    let build = move || self.generate(job.target, None, &OnceCell::new());
                    let task = std::thread::Builder::new()
                        .spawn_scoped(scope, build)
                        .map_err(|error| {
                            format!("could not start build for {}: {error}", job.target)
                        })?;
                    tasks.push(task);
                }
                for task in tasks {
                    output.push(
                        task.join()
                            .map_err(|_| "target code generation panicked")??,
                    );
                }
                Ok::<(), String>(())
            })?;
        }
        Ok(output)
    }

    fn generate(
        &self,
        target: &str,
        compiler: Option<&Program>,
        image: &OnceCell<Answer<Image>>,
    ) -> Answer<Vec<u8>> {
        let artifacts = self.artifact_cache.map(|(directory, identity)| {
            Cache::new(
                directory,
                target,
                self.program,
                self.aot_only,
                self.entry,
                identity,
            )
        });
        let load_image = || {
            image
                .get_or_init(|| self.image())
                .as_ref()
                .map_err(Clone::clone)
        };
        let prefer_image_error = |error| load_image().err().unwrap_or(error);
        let direct = || {
            let loaded;
            let compiler = match compiler {
                Some(compiler) => compiler,
                None => {
                    loaded = seed::compiler()?;
                    &loaded
                }
            };
            match load_image()? {
                Image::Basic(executable) => {
                    executable.emit_aot(target, compiler, artifacts.as_ref())
                }
                Image::Verified(executable) => {
                    if self.entry.is_none()
                        && let Some(artifact) =
                            executable.verified_status(target, compiler, artifacts.as_ref())?
                    {
                        return Ok(artifact);
                    }
                    let artifact = if self.aot_only {
                        executable.verified_command(
                            target,
                            self.entry,
                            compiler,
                            artifacts.as_ref(),
                        )
                    } else {
                        executable.verified_application(target, false, compiler, artifacts.as_ref())
                    }?;
                    artifact.ok_or_else(|| "E_AOT_ENTRY: no runnable public functions".into())
                }
            }
        };
        let artifact = match (&artifacts, self.template) {
            (_, Some(_)) => {
                Build::Unsupported("an application runtime template was requested".into())
            }
            (Some(cache), None) => cache.build(None, direct).map_err(&prefer_image_error)?,
            (None, None) => Build::from(direct()),
        };
        if let Some(Err(error)) = image.get() {
            return Err(error.clone());
        }
        match artifact {
            Build::Ready(artifact) => Ok(artifact),
            Build::Unsupported(error) if self.aot_only => Err(error),
            Build::Unsupported(error) => {
                let template = match (self.template, self.runtime_dir) {
                    (Some(path), _) => read(path),
                    (None, Some(directory)) => read(&directory.join(seed::template_name(target)?)),
                    (None, None) => discover_template(target, self.host)
                        .map_err(|diagnostic| format!("{error}\n{diagnostic}")),
                }
                .map_err(&prefer_image_error)?;
                let link = |template| {
                    load_image()?;
                    seed::link_application(
                        template,
                        &application::encode(self.verified, self.program),
                        target,
                    )
                };
                if let Some(cache) = &artifacts {
                    let identity = Sha256::digest(&template).into();
                    let artifact = cache
                        .build(Some(identity), || link(template))
                        .map_err(&prefer_image_error)?;
                    match artifact {
                        Build::Ready(bytes) => Ok(bytes),
                        Build::Unsupported(error) => Err(error),
                    }
                } else {
                    link(template)
                }
            }
        }
    }
}

fn discover_template(target: &str, host: &str) -> Answer<Vec<u8>> {
    let name = seed::template_name(target)?;
    // WASI does not provide a /proc-style executable lookup. A command host
    // can name the module in argv[0] and grant access through a preopen.
    let executable = std::env::current_exe()
        .ok()
        .or_else(|| std::env::args_os().next().map(PathBuf::from));
    if let Some(executable) = &executable {
        let installed = containing_directory(executable)
            .join("amber-runtimes")
            .join(name);
        match fs::read(&installed) {
            Ok(template) => return Ok(template),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "E_RUNTIME_TEMPLATE: {}: {error}",
                    installed.display()
                ));
            }
        }
    }
    if let Some(template) = seed::embedded_template(target) {
        return Ok(template);
    }
    if target == host
        && let Some(executable) = executable
        && let Ok(template) = fs::read(executable)
    {
        return Ok(template);
    }
    Err(format!(
        "E_RUNTIME_TEMPLATE: install amber-runtimes/{name} next to the compiler or pass --runtime-dir or --runtime-template"
    ))
}
