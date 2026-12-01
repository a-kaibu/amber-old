mod analysis;
mod application;
mod artifact_cache;
#[cfg(all(feature = "browser", target_arch = "wasm32", target_os = "unknown"))]
mod browser;
mod build_command;
mod filesystem;
mod format;
mod gate;
mod ir;
mod lint;
mod lsp;
mod package;
mod patch;
mod portable_host;
mod project;
mod proof;
mod seed;
mod simulate;
mod solver;
mod storage;
mod test_command;
mod text;
mod validate_go;
mod value;
mod wasm_format;
#[cfg(all(
    target_os = "windows",
    any(feature = "command-runtime", feature = "compiler-runtime")
))]
#[path = "ir/aot/native_command/windows_stub.rs"]
mod windows_stub;

use crate::ir::{Answer, Program};
use sha2::{Digest, Sha256};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

fn main() -> ExitCode {
    #[cfg(feature = "command-runtime")]
    let outcome = proof::run_aot_command();
    #[cfg(not(feature = "command-runtime"))]
    let outcome = seed::embedded().and_then(|bytes| {
        if application::is_application(bytes) {
            application::installed(bytes)
        } else if cfg!(feature = "application-runtime") {
            Err("E_RUNTIME_TEMPLATE: no Amber application is linked".into())
        } else {
            let args: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
            command(&args)
        }
    });
    match outcome {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("amber: {error}");
            ExitCode::FAILURE
        }
    }
}

fn command(args: &[PathBuf]) -> Answer<bool> {
    if let [mode] = args
        && mode == Path::new("lsp")
    {
        return lsp::run();
    }
    match args {
        [mode] if mode == Path::new("fmt") => return format::run(Path::new("."), false),
        [mode, flag] if mode == Path::new("fmt") && flag == Path::new("--check") => {
            return format::run(Path::new("."), true);
        }
        [mode, path] if mode == Path::new("fmt") => return format::run(path, false),
        [mode, flag, path] if mode == Path::new("fmt") && flag == Path::new("--check") => {
            return format::run(path, true);
        }
        [mode, path, option] if mode == Path::new("fmt") && option == Path::new("--check") => {
            return format::run(path, true);
        }
        [mode, ..] if mode == Path::new("fmt") => {
            return Err("usage: amber-standalone fmt [PATH] [--check]".into());
        }
        _ => {}
    }
    match args {
        [mode, project, options @ ..]
            if mode == Path::new("run")
                && options
                    .first()
                    .is_none_or(|option| option.to_string_lossy().starts_with("--")) =>
        {
            return application::run_project(project, application::Options::parse(options)?);
        }
        [mode, image, options @ ..] if mode == Path::new("run-ir") => {
            return application::run_ir(&read(image)?, application::Options::parse(options)?);
        }
        _ => {}
    }
    let (report, json_output) = match args {
        [flag, rest @ ..] if flag == Path::new("--json") => (rest, true),
        _ => (args, false),
    };
    match report {
        [mode, source, options @ ..] if mode == Path::new("check") => {
            analysis::check(source, options, json_output, false)
        }
        [mode, options @ ..] if mode == Path::new("lint") => {
            let (source, options) = match options {
                [source, rest @ ..] if !source.as_os_str().to_string_lossy().starts_with("--") => {
                    (source.as_path(), rest)
                }
                _ => (Path::new("."), options),
            };
            analysis::check(source, options, json_output, true)
        }
        [mode, current, previous] if mode == Path::new("compare") => {
            analysis::compare(current, previous)
        }
        [mode, project] if mode == Path::new("spec-check") => {
            analysis::spec_check(project, None).map(|()| true)
        }
        [mode, project, function] if mode == Path::new("spec-check") => {
            analysis::spec_check(project, Some(function)).map(|()| true)
        }
        [mode, project] if mode == Path::new("api") => analysis::api(project, None).map(|()| true),
        [mode, project, symbol] if mode == Path::new("api") => {
            analysis::api(project, Some(symbol)).map(|()| true)
        }
        [mode, ..] if mode == Path::new("compare") => {
            Err("usage: amber-standalone compare CURRENT PREVIOUS".into())
        }
        [mode, ..] if mode == Path::new("spec-check") => {
            Err("usage: amber-standalone spec-check PROJECT [FUNCTION]".into())
        }
        [mode, ..] if mode == Path::new("api") => {
            Err("usage: amber-standalone api PROJECT [SYMBOL]".into())
        }
        _ => compile_command(args).map(|()| true),
    }
}

fn compile_command(args: &[PathBuf]) -> Answer<()> {
    match args {
        [mode] if mode == Path::new("init") => project::init(Path::new(".")),
        [mode, directory] if mode == Path::new("init") => project::init(directory),
        [mode, options @ ..] if mode == Path::new("build") => build_command::run(options),
        [mode, source, output] if mode == Path::new("emit-ir") => {
            let input = read(source)?;
            let compiled = compile(&seed::compiler()?, &input)?;
            Program::read(&compiled)?;
            write(output, &compiled)
        }
        [mode, project, output] if mode == Path::new("emit-core") => {
            emit_core(project, output, None)
        }
        [mode, project, output, flag, cache] if mode == Path::new("emit-core") && flag == Path::new("--cache") => {
            emit_core(project, output, Some(cache))
        }
        [mode, directory, output] if mode == Path::new("assemble") => {
            write(output, &compiler_source(directory)?)
        }
        [mode, source, output] if mode == Path::new("snapshot") => {
            gate::snapshot(source, output)
        }
        [mode, source] if mode == Path::new("snapshot") => {
            gate::snapshot(source, &gate::default_baseline(source))
        }
        [mode, source, baseline, options @ ..] if mode == Path::new("gate") => {
            gate::run(source, baseline, options)
        }
        [mode, source] if mode == Path::new("gate") => {
            gate::run(source, &gate::default_baseline(source), &[])
        }
        [mode, source, expression] if mode == Path::new("eval") => {
            let source = project::verification_source(source)?;
            let expression = expression.to_str().ok_or("expression is not UTF-8")?;
            let expression = checked_source(expression.as_bytes())?;
            let answer = seed::compiler()?.text_entry("a_playground_evaluate", &[&source, expression], &mut solver::solve)?;
            io::stdout().write_all(&answer).map_err(|error| error.to_string())
        }
        [mode, source, options @ ..] if mode == Path::new("patch") => patch::run(source, options),
        [mode, source] if mode == Path::new("protocols") => {
            let source = project::verification_source(source)?;
            let result = seed::compiler()?.text_entry("a_protocol_command", &[&source, b""], &mut solver::solve)?;
            io::stdout().write_all(&result).map_err(|error| error.to_string())
        }
        [mode, project, output] if mode == Path::new("emit-go") => {
            validate_go::emit(project, output)
        }
        [mode, operation, directory] if mode == Path::new("package") && operation == Path::new("hash") => {
            package::hash(directory)
        }
        [mode, project, package, output] if mode == Path::new("package") => {
            validate_go::emit_package(project, package, output)
        }
        [mode, project, candidate, options @ ..] if mode == Path::new("validate-go") => {
            validate_go::run(project, candidate, options)
        }
        [mode, source, entry, options @ ..] if mode == Path::new("run") => run(source, entry, options),
        [mode, source, entry, options @ ..] if mode == Path::new("sweep") => {
            simulate::sweep(source, entry, options)
        }
        [mode, source, options @ ..] if mode == Path::new("simulate") => {
            simulate::simulate(source, options)
        }
        [mode, source, options @ ..] if mode == Path::new("test") || mode == Path::new("bench") => {
            test_command::run(source, options, mode == Path::new("bench"))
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
            write(output, &self_compile(&read(source)?, false)?)
        }
        [mode, source, output, require]
            if mode == Path::new("self-compile") && require == Path::new("--require-aot") =>
        {
            write(output, &self_compile(&read(source)?, true)?)
        }
        [mode, source, output, aot, flag, target]
            if mode == Path::new("self-compile") && aot == Path::new("--aot") && flag == Path::new("--target") =>
        {
            let target = target.to_str().ok_or("invalid AOT target")?;
            let input = read(source)?;
            let program = Program::read(&self_compile(&input, false)?)?;
            let executable = program.emit_byte_command("a_compile_portable", true, target, &seed::compiler()?, None)?;
            filesystem::atomic_write(output, &executable, None)?;
            if !executable.starts_with(b"\0asm") { mark_executable(output)?; }
            Ok(())
        }
        [mode, source, template, output, aot]
            if mode == Path::new("link-compiler") && aot == Path::new("--aot") =>
        {
            let compiler = seed::compiler()?;
            let image = compile(&compiler, &read(source)?)?;
            let executable = ir::link_compiler_image(&image, read(template)?, &compiler)?;
            filesystem::atomic_write(output, &executable, None)?;
            if !executable.starts_with(b"\\0asm") { mark_executable(output)?; }
            Ok(())
        }
        [mode, source, template, output] if mode == Path::new("link-compiler") => {
            let image = self_compile(&read(source)?, false)?;
            let executable = seed::link(read(template)?, &image)?;
            write(output, &executable)?;
            if !executable.starts_with(b"\0asm") { mark_executable(output)?; }
            Ok(())
        }
        _ => Err("usage: amber-standalone init [DIRECTORY] | lsp | fmt [PATH] [--check] | build PROJECT [--target TARGET ...] [-o OUTPUT | --out-dir DIR] [--cache DIR] [--artifact-cache DIR] | check PROJECT [--cache DIR] [--json] | lint [PROJECT] [--cache DIRECTORY] [--json] | eval PROJECT EXPRESSION | run PROJECT [--storage FILE | --replay FILE] [--network FILE] [--tcp MANIFEST] [--files MANIFEST] [--wall-clock] [--system-random [--record-entropy]] | run PROJECT FUNCTION [--args JSON] [--seed UINT32] [--faults JSON] [--storage FILE | --replay FILE] [--network FILE] [--tcp MANIFEST] [--files MANIFEST] [--wall-clock] [--system-random [--record-entropy]] [--tests] | sweep PROJECT FUNCTION [OPTIONS] | simulate PROJECT [NAME] [--record FILE] | test PROJECT [--filter NAME] [--kind KIND] [--cache DIR] [--record FILE | --replay FILE] | bench PROJECT [--iterations N] [--filter NAME] | snapshot PROJECT [OUTPUT] | gate PROJECT [BASELINE [OUTPUT]] | patch PROJECT CANDIDATE [--baseline FILE] [--write] | compare CURRENT PREVIOUS | spec-check PROJECT [FUNCTION] | api PROJECT [SYMBOL] | protocols PROJECT | emit-go PROJECT OUTPUT | package hash DIRECTORY | package PROJECT NAME OUTPUT | validate-go PROJECT SOURCE.go [--strict] | emit-ir SOURCE OUTPUT | emit-core PROJECT OUTPUT [--cache DIR] | run-ir IMAGE [OPTIONS] | assemble COMPILER_DIR SOURCE | self-compile SOURCE OUTPUT [--require-aot | --aot --target TARGET] | link-compiler SOURCE TEMPLATE OUTPUT [--aot] | certify SOURCE OUTPUT [--cache DIR] | audit SOURCE CERTIFICATE".into()),
    }
}

fn run(source: &Path, entry: &Path, options: &[PathBuf]) -> Answer<()> {
    let entry = entry.to_str().ok_or("function name is not UTF-8")?;
    let mut args = Vec::new();
    let mut seed: Option<u32> = None;
    let mut faults = None;
    let mut include_tests = false;
    let mut replay: Option<proof::Recording> = None;
    let mut storage_file = None;
    let mut sources = proof::EffectSources::default();
    let mut options = options.iter();
    while let Some(flag) = options.next() {
        let option = flag.to_str().ok_or("run flag is not UTF-8")?;
        if option == "--tests" {
            include_tests = true;
            continue;
        }
        if option == "--wall-clock" {
            sources.clock = proof::Clock::Wall;
            continue;
        }
        if option == "--system-random" {
            sources.random = proof::Random::System;
            continue;
        }
        if option == "--record-entropy" {
            sources.record_entropy = true;
            continue;
        }
        let value = options
            .next()
            .ok_or_else(|| format!("missing value for {option}"))?;
        if matches!(option, "--replay" | "--foreign-trace") {
            replay = Some(proof::Recording::parse(&read(value)?)?);
            continue;
        }
        if option == "--storage" {
            storage_file = Some(value.as_path());
            continue;
        }
        if option == "--network" && sources.udp.is_none() {
            sources.udp = Some(value.as_path());
            continue;
        }
        if option == "--tcp" && sources.tcp.is_none() {
            sources.tcp = Some(value.as_path());
            continue;
        }
        if option == "--files" && sources.files.is_none() {
            sources.files = Some(value.as_path());
            continue;
        }
        let value = value.to_str().ok_or("run flag value is not UTF-8")?;
        match option {
            "--args" => args = simulate::parse_args(value)?,
            "--seed" => {
                seed = Some(
                    value
                        .parse()
                        .map_err(|_| "E_INPUT: seed must be an unsigned 32-bit integer")?,
                )
            }
            "--faults" => faults = Some(simulate::parse_faults(value)?),
            _ => return Err(format!("unknown run option {option}")),
        }
    }
    if sources.record_entropy && sources.random != proof::Random::System {
        return Err("--record-entropy requires --system-random".into());
    }
    let seed = seed
        .or_else(|| replay.as_ref().map(|input| input.seed))
        .unwrap_or(1);
    let faults = faults
        .or_else(|| replay.as_ref().map(|input| input.faults.clone()))
        .unwrap_or_default();
    let source = project::pack(source, include_tests, &read)?;
    let program = proof::Executable::load(&seed::compiler()?, &source)?;
    let request = proof::Run {
        args,
        seed,
        faults,
        replay: replay.as_ref(),
        sources,
        trace: true,
    };
    let recording = match storage_file {
        Some(path) => storage::run(&program, entry, request, path)?,
        None => program.run(entry, request)?,
    };
    let result = serde_json::to_string(&recording).map_err(|error| error.to_string())?;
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

fn emit_core(source: &Path, output: &Path, cache: Option<&Path>) -> Answer<()> {
    let input = project::verification_source(source)?;
    let image = proof::Executable::emit(&seed::compiler()?, &input, cache)?;
    filesystem::atomic_write(output, &image, None)
}

fn self_compile(input: &[u8], require_aot: bool) -> Answer<Vec<u8>> {
    let (first, linked_image) = {
        let compiler = seed::compiler()?;
        let linked_image = compiler.aot_image_sha256();
        if require_aot && linked_image.is_none() {
            return Err(
                "E_SELF_COMPILE_AOT: the running compiler has no linked AOT image fingerprint"
                    .into(),
            );
        }
        (compile(&compiler, input)?, linked_image)
    };
    if linked_image.is_some_and(|expected| Sha256::digest(&first)[..] == expected) {
        // This compiler is the AOT translation of the IR it just emitted.
        return Ok(first);
    }
    if require_aot {
        return Err(
            "E_SELF_COMPILE_AOT: the source did not reproduce the running compiler's IR".into(),
        );
    }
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
