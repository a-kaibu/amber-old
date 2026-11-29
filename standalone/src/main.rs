mod ir;
mod project;
mod proof;
mod text;
mod value;

use crate::ir::{Answer, Program};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const SEED: &[u8] = include_bytes!("../seed/compiler.ir");

fn main() -> ExitCode {
    match command(env::args_os().skip(1).map(PathBuf::from).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("amber: {error}");
            ExitCode::FAILURE
        }
    }
}

fn command(args: Vec<PathBuf>) -> Answer<()> {
    match args.as_slice() {
        [mode, flag, target, source, output_flag, output]
            if mode == Path::new("build") && flag == Path::new("--target") && output_flag == Path::new("-o") =>
        {
            let target = target.to_str().ok_or("target name is not UTF-8")?;
            let compiled = compile(&Program::read(SEED)?, &read(source)?)?;
            let artifact = Program::read(&compiled)?.emit_aot(target)?;
            write(output, &artifact)?;
            if target == "x86_64-linux" {
                mark_executable(output)?;
            }
            Ok(())
        }
        [mode, source, output] if mode == Path::new("emit-ir") => {
            let input = read(source)?;
            let compiled = compile(&Program::read(SEED)?, &input)?;
            Program::read(&compiled)?.check_text_entry("a_main", 1)?;
            write(output, &compiled)
        }
        [mode, image] if mode == Path::new("run-ir") => {
            let program = Program::read(&read(image)?)?;
            let mut input = Vec::new();
            io::stdin().read_to_end(&mut input).map_err(|error| error.to_string())?;
            let output = program.text_entry("a_main", &[&input], &mut no_solver)?;
            io::stdout().write_all(&output).map_err(|error| error.to_string())
        }
        [mode, directory, output] if mode == Path::new("assemble") => {
            write(output, &compiler_source(directory)?)
        }
        [mode, source, output] if mode == Path::new("certify") => {
            certify(source, output, None)
        }
        [mode, source, output, flag, cache]
            if mode == Path::new("certify") && flag == Path::new("--cache") =>
        {
            certify(source, output, Some(cache))
        }
        [mode, source, certificate] if mode == Path::new("audit") => {
            let input = project::verification_source(source)?;
            let count = proof::audit(&Program::read(SEED)?, &input, &read(certificate)?)?;
            println!("{{\"certified\":{count}}}");
            Ok(())
        }
        [mode, source, output] if mode == Path::new("self-compile") => {
            let input = read(source)?;
            let first = compile(&Program::read(SEED)?, &input)?;
            let second = compile(&Program::read(&first)?, &input)?;
            let third = compile(&Program::read(&second)?, &input)?;
            if second != third {
                return Err("Amber IR changed between compiler generations".into());
            }
            write(output, &third)
        }
        _ => Err("usage: amber-standalone build --target TARGET SOURCE -o OUTPUT | emit-ir SOURCE OUTPUT | run-ir IMAGE | assemble COMPILER_DIR SOURCE | self-compile SOURCE OUTPUT | certify SOURCE OUTPUT [--cache DIR] | audit SOURCE CERTIFICATE".into()),
    }
}

fn certify(source: &Path, output: &Path, cache: Option<&Path>) -> Answer<()> {
    let input = project::verification_source(source)?;
    let report = proof::certify(&Program::read(SEED)?, &input, cache)?;
    write(output, &report.certificate)?;
    println!(
        "{{\"proved\":{},\"reused\":{}}}",
        report.proved, report.reused
    );
    Ok(())
}

#[cfg(unix)]
fn mark_executable(path: &Path) -> Answer<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755))
        .map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(not(unix))]
fn mark_executable(_: &Path) -> Answer<()> {
    Ok(())
}

fn no_solver(_: &[u8]) -> Answer<Vec<u8>> {
    Err("SMT solver is unavailable in this host".into())
}

fn compile(compiler: &Program, source: &[u8]) -> Answer<Vec<u8>> {
    compiler.text_entry(
        "a_compile_portable",
        &[checked_source(source)?],
        &mut no_solver,
    )
}

fn checked_source(source: &[u8]) -> Answer<&[u8]> {
    let source = source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source);
    std::str::from_utf8(source).map_err(|_| "Amber source is not UTF-8")?;
    if source.iter().any(|byte| matches!(byte, 28..=31)) {
        return Err("Amber source contains reserved control bytes".into());
    }
    Ok(source)
}

fn compiler_source(directory: &Path) -> Answer<Vec<u8>> {
    let entry = directory.join("compiler.amber");
    let mut paths = Vec::new();
    compiler_files(directory, &mut paths)?;
    paths.sort();
    let mut source = Vec::new();
    for path in std::iter::once(&entry).chain(paths.iter().filter(|path| **path != entry)) {
        source.extend(read(path)?);
        source.push(b'\n');
    }
    Ok(source)
}

fn compiler_files(directory: &Path, sources: &mut Vec<PathBuf>) -> Answer<()> {
    let entries =
        fs::read_dir(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let kind = entry.file_type().map_err(|error| error.to_string())?;
        if kind.is_dir() {
            compiler_files(&entry.path(), sources)?;
        } else if kind.is_file() && entry.path().extension().is_some_and(|ext| ext == "amber") {
            sources.push(entry.path());
        }
    }
    Ok(())
}

fn read(path: &Path) -> Answer<Vec<u8>> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn write(path: &Path, data: &[u8]) -> Answer<()> {
    fs::write(path, data).map_err(|error| format!("{}: {error}", path.display()))
}
