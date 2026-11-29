use crate::application::Image;
use crate::artifact_cache::{Build, Cache};
use crate::filesystem::{atomic_write, containing_directory};
use crate::ir::{Answer, Program};
use crate::proof::Executable;
use crate::{application, compile, mark_executable, project, read, seed};
use sha2::{Digest, Sha256};
use std::env::consts::{ARCH, OS};
use std::fs;
use std::path::{Path, PathBuf};

pub fn run(options: &[PathBuf]) -> Answer<()> {
    let mut source = None;
    let mut output = None;
    let mut target = None;
    let mut template = None;
    let mut cache = None;
    let mut artifact_cache = None;
    let mut aot_only = false;
    let mut options = options.iter();
    while let Some(option) = options.next() {
        if option == Path::new("--target") && target.is_none() {
            target = Some(
                options
                    .next()
                    .and_then(|value| value.to_str())
                    .ok_or("missing build target")?,
            );
        } else if option == Path::new("-o") && output.is_none() {
            output = Some(options.next().ok_or("missing build output path")?.as_path());
        } else if option == Path::new("--runtime-template") && template.is_none() {
            template = Some(
                options
                    .next()
                    .ok_or("missing runtime template path")?
                    .as_path(),
            );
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
        } else if !option.to_string_lossy().starts_with('-') && source.is_none() {
            source = Some(option.as_path());
        } else {
            return Err(format!("unexpected build argument {}", option.display()));
        }
    }
    let source = source.ok_or("usage: amber-standalone build PROJECT [--target TARGET] [-o OUTPUT] [--cache DIRECTORY] [--artifact-cache DIRECTORY] [--aot | --runtime-template FILE]")?;
    let default_target = if ARCH == "wasm32" {
        "wasm32-wasip3".to_owned()
    } else {
        format!("{ARCH}-{OS}")
    };
    let target = match target.unwrap_or(default_target.as_str()) {
        "wasm32-wasi" => "wasm32-wasip3",
        target => target,
    };
    if aot_only && template.is_some() {
        return Err("--aot and --runtime-template are mutually exclusive".into());
    }
    let output = output.unwrap_or_else(|| match target {
        "wasm32-browser" | "wasm32-wasip3" => Path::new("build/amber-program.wasm"),
        target if target.ends_with("-windows") => Path::new("build/amber-program.exe"),
        _ => Path::new("build/amber-program"),
    });

    let compiler = seed::compiler()?;
    let source = project::verification_source(source)?;
    let verified = project::is_verified(&compiler, &source)?;
    let (image, program) = if verified {
        let manifest = Executable::emit(&compiler, &source, cache)?;
        let executable = Executable::read(&manifest)?;
        (Image::Verified(executable), manifest)
    } else {
        let image = compile(&compiler, &source)?;
        let executable = Program::read(&image)?;
        executable.application_entry()?;
        (Image::Basic(executable), image)
    };
    let artifacts = artifact_cache
        .map(|directory| Cache::new(directory, target, &program))
        .transpose()?;
    let direct = || match &image {
        Image::Basic(executable) => executable.emit_aot(target, &compiler),
        Image::Verified(executable) => executable.direct_program()?.emit_aot(target, &compiler),
    };
    let artifact = match (&artifacts, template) {
        (_, Some(_)) => Build::Unsupported("an application runtime template was requested".into()),
        (Some(cache), None) => cache.build(None, direct)?,
        (None, None) => Build::from(direct()),
    };
    let artifact = match artifact {
        Build::Ready(artifact) => artifact,
        Build::Unsupported(error) if aot_only => return Err(error),
        Build::Unsupported(error) => {
            let template = match template {
                Some(path) => read(path)?,
                None => discover_template(target, &default_target)
                    .map_err(|diagnostic| format!("{error}\n{diagnostic}"))?,
            };
            let image = application::encode(verified, &program);
            if let Some(cache) = &artifacts {
                let identity = Sha256::digest(&template).into();
                let artifact = cache.build(Some(identity), || {
                    seed::link_application(template, &image, target)
                })?;
                match artifact {
                    Build::Ready(bytes) => bytes,
                    Build::Unsupported(error) => return Err(error),
                }
            } else {
                seed::link_application(template, &image, target)?
            }
        }
    };
    let parent = containing_directory(output);
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    atomic_write(output, &artifact, None)?;
    if target.ends_with("-linux") || target.ends_with("-macos") {
        mark_executable(output)?;
    }
    Ok(())
}

fn discover_template(target: &str, host: &str) -> Answer<Vec<u8>> {
    let name = match target {
        "x86_64-linux" | "aarch64-linux" | "aarch64-macos" => target.to_owned(),
        "x86_64-windows" | "aarch64-windows" => format!("{target}.exe"),
        "wasm32-wasip3" | "wasm32-browser" => format!("{target}.wasm"),
        _ => {
            return Err(format!(
                "E_RUNTIME_TEMPLATE: unknown runtime target {target}"
            ));
        }
    };
    // WASI does not provide a /proc-style executable lookup. A command host
    // can name the module in argv[0] and grant access through a preopen.
    let executable = std::env::current_exe()
        .ok()
        .or_else(|| std::env::args_os().next().map(PathBuf::from));
    if let Some(executable) = executable {
        let installed = containing_directory(&executable)
            .join("amber-runtimes")
            .join(&name);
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
        if target == host
            && let Ok(template) = fs::read(&executable)
        {
            return Ok(template);
        }
    }
    Err(format!(
        "E_RUNTIME_TEMPLATE: install amber-runtimes/{name} next to the compiler or pass --runtime-template"
    ))
}
