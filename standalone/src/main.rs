mod ir;
mod project;
mod proof;
mod seed;
mod solver;
mod text;
mod value;

use crate::ir::{Answer, Program};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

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
            let compiled = compile(&seed::compiler()?, &read(source)?)?;
            let artifact = Program::read(&compiled)?.emit_aot(target)?;
            write(output, &artifact)?;
            if target.ends_with("-linux") || target.ends_with("-macos") {
                mark_executable(output)?;
            }
            Ok(())
        }
        [mode, source, output] if mode == Path::new("emit-ir") => {
            let input = read(source)?;
            let compiled = compile(&seed::compiler()?, &input)?;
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
        [mode, source] if mode == Path::new("check") => {
            proof::verify(&seed::compiler()?, &project::verification_source(source)?)?;
            println!("Amber source checked");
            Ok(())
        }
        [mode, source, entry] if mode == Path::new("run") => run(source, entry, Path::new("[]")),
        [mode, source, entry, flag, json] if mode == Path::new("run") && flag == Path::new("--args") => {
            run(source, entry, json)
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
            let count = proof::audit(&seed::compiler()?, &input, &read(certificate)?)?;
            println!("{{\"certified\":{count}}}");
            Ok(())
        }
        [mode, source, output] if mode == Path::new("self-compile") => {
            write(output, &self_compile(&read(source)?)?)
        }
        [mode, source, template, output] if mode == Path::new("link-compiler") => {
            let image = self_compile(&read(source)?)?;
            let executable = seed::link(read(template)?, &image)?;
            write(output, &executable)?;
            if !executable.starts_with(b"\0asm") { mark_executable(output)?; }
            Ok(())
        }
        _ => Err("usage: amber-standalone build --target TARGET SOURCE -o OUTPUT | check PROJECT | run PROJECT FUNCTION [--args JSON] | emit-ir SOURCE OUTPUT | run-ir IMAGE | assemble COMPILER_DIR SOURCE | self-compile SOURCE OUTPUT | link-compiler SOURCE TEMPLATE OUTPUT | certify SOURCE OUTPUT [--cache DIR] | audit SOURCE CERTIFICATE".into()),
    }
}

fn run(source: &Path, entry: &Path, args: &Path) -> Answer<()> {
    let entry = entry.to_str().ok_or("function name is not UTF-8")?;
    let args = args.to_str().ok_or("arguments are not UTF-8")?;
    let source = project::verification_source(source)?;
    let result = proof::run(&seed::compiler()?, &source, entry, args)?;
    println!("{result}");
    Ok(())
}

fn certify(source: &Path, output: &Path, cache: Option<&Path>) -> Answer<()> {
    let input = project::verification_source(source)?;
    let report = proof::certify(&seed::compiler()?, &input, cache)?;
    write(output, &report.certificate)?;
    println!(
        "{{\"proved\":{},\"reused\":{}}}",
        report.proved, report.reused
    );
    Ok(())
}

fn self_compile(input: &[u8]) -> Answer<Vec<u8>> {
    let first = compile(&seed::compiler()?, input)?;
    let second = compile(&Program::read(&first)?, input)?;
    let third = compile(&Program::read(&second)?, input)?;
    if second != third {
        return Err("Amber IR changed between compiler generations".into());
    }
    Ok(third)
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
