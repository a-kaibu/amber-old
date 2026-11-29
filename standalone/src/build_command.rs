use crate::filesystem::{atomic_write, containing_directory};
use crate::ir::{Answer, Program};
use crate::proof::Executable;
use crate::{application, compile, mark_executable, project, read, seed};
use std::env::consts::{ARCH, OS};
use std::fs;
use std::path::{Path, PathBuf};

pub fn run(options: &[PathBuf]) -> Answer<()> {
    let mut source = None;
    let mut output = None;
    let mut target = None;
    let mut template = None;
    let mut cache = None;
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
        } else if option == Path::new("--aot") {
            aot_only = true;
        } else if !option.to_string_lossy().starts_with('-') && source.is_none() {
            source = Some(option.as_path());
        } else {
            return Err(format!("unexpected build argument {}", option.display()));
        }
    }
    let source = source.ok_or("usage: amber-standalone build PROJECT [--target TARGET] [-o OUTPUT] [--cache DIRECTORY] [--aot | --runtime-template FILE]")?;
    let default_target = if ARCH == "wasm32" {
        "wasm32-wasi".to_owned()
    } else {
        format!("{ARCH}-{OS}")
    };
    let target = target.unwrap_or(default_target.as_str());
    if aot_only && template.is_some() {
        return Err("--aot and --runtime-template are mutually exclusive".into());
    }
    let output = output.unwrap_or_else(|| match target {
        "wasm32-browser" | "wasm32-wasi" | "wasm32-wasip3" => Path::new("build/amber-program.wasm"),
        target if target.ends_with("-windows") => Path::new("build/amber-program.exe"),
        _ => Path::new("build/amber-program"),
    });

    let compiler = seed::compiler()?;
    let source = project::verification_source(source)?;
    let verified = project::is_verified(&compiler, &source)?;
    let (artifact, program) = if verified {
        let manifest = Executable::emit(&compiler, &source, cache)?;
        let executable = Executable::read(&manifest)?;
        let artifact = if template.is_none() {
            executable
                .direct_program()
                .and_then(|program| program.emit_aot(target, &compiler))
        } else {
            Err("an application runtime template was requested".into())
        };
        (artifact, manifest)
    } else {
        let image = compile(&compiler, &source)?;
        let executable = Program::read(&image)?;
        executable.application_entry()?;
        let artifact = if template.is_none() {
            executable.emit_aot(target, &compiler)
        } else {
            Err("an application runtime template was requested".into())
        };
        (artifact, image)
    };
    let artifact = match artifact {
        Ok(artifact) => artifact,
        Err(error) if aot_only => return Err(error),
        Err(error) => {
            let template = match template {
                Some(path) => read(path)?,
                None if ARCH != "wasm32" && target == default_target => {
                    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
                    read(&executable)?
                }
                None => {
                    return Err(format!(
                        "{error}\nE_RUNTIME_TEMPLATE: provide a compiler executable for {target} with --runtime-template"
                    ));
                }
            };
            let image = application::encode(verified, &program);
            seed::link_application(template, &image, target)?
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
