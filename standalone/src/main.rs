mod ir;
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
        _ => Err("usage: amber-standalone emit-ir SOURCE OUTPUT | run-ir IMAGE | assemble COMPILER_DIR SOURCE | self-compile SOURCE OUTPUT".into()),
    }
}

fn no_solver(_: &[u8]) -> Answer<Vec<u8>> {
    Err("SMT solver is unavailable in this host".into())
}

fn compile(compiler: &Program, source: &[u8]) -> Answer<Vec<u8>> {
    let source = source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source);
    std::str::from_utf8(source).map_err(|_| "Amber source is not UTF-8")?;
    if source.iter().any(|byte| matches!(byte, 28..=31)) {
        return Err("Amber source contains reserved control bytes".into());
    }
    compiler.text_entry("a_compile_portable", &[source], &mut no_solver)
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
