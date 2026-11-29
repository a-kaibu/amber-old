use crate::filesystem::{atomic_write, containing_directory};
use crate::ir::{Answer, Program};
use crate::proof::Executable;
use crate::{compile, mark_executable, no_solver, project, seed};
use std::env::consts::{ARCH, OS};
use std::fs;
use std::path::{Path, PathBuf};

pub fn run(options: &[PathBuf]) -> Answer<()> {
    let mut source = None;
    let mut output = None;
    let mut target = None;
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
        } else if !option.to_string_lossy().starts_with('-') && source.is_none() {
            source = Some(option.as_path());
        } else {
            return Err(format!("unexpected build argument {}", option.display()));
        }
    }
    let source =
        source.ok_or("usage: amber-standalone build PROJECT [--target TARGET] [-o OUTPUT]")?;
    let default_target = if ARCH == "wasm32" {
        "wasm32-wasi".to_owned()
    } else {
        format!("{ARCH}-{OS}")
    };
    let target = target.unwrap_or(default_target.as_str());
    let output = output.unwrap_or_else(|| match target {
        "wasm32-browser" | "wasm32-wasi" | "wasm32-wasip3" => Path::new("build/amber-program.wasm"),
        target if target.ends_with("-windows") => Path::new("build/amber-program.exe"),
        _ => Path::new("build/amber-program"),
    });

    let compiler = seed::compiler()?;
    let source = project::verification_source(source)?;
    let mode = compiler.text_entry("a_verified_source_mode", &[&source], &mut no_solver)?;
    let program = if mode == b"verified" {
        Executable::load(&compiler, &source)?.scalar_program()?
    } else {
        Program::read(&compile(&compiler, &source)?)?
    };
    let artifact = program.emit_aot(target)?;
    let parent = containing_directory(output);
    fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
    atomic_write(output, &artifact, None)?;
    if target.ends_with("-linux") || target.ends_with("-macos") {
        mark_executable(output)?;
    }
    Ok(())
}
