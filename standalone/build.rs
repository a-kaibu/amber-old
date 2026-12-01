use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

#[allow(dead_code)]
#[path = "src/seed/slots.rs"]
mod slots;

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut inputs = vec![
        PathBuf::from("Cargo.lock"),
        PathBuf::from("Cargo.toml"),
        PathBuf::from("build.rs"),
    ];
    for directory in ["src", "seed", "../stdlib"] {
        sources(&root, Path::new(directory), &mut inputs);
    }
    inputs.sort();
    let mut hash = Sha256::new();
    for input in inputs {
        println!("cargo:rerun-if-changed={}", input.display());
        let name = input.to_str().unwrap().replace('\\', "/");
        let bytes = fs::read(root.join(&input)).unwrap();
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    println!("cargo:rustc-env=AMBER_CODEGEN_ID={:x}", hash.finalize());
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    runtime_bundle(&output);
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32")
        && env::var_os("CARGO_FEATURE_COMMAND_RUNTIME").is_some()
    {
        for name in ["amber_frame_push", "amber_frame_pop"] {
            println!("cargo:rustc-link-arg=--export={name}");
        }
    }
    if env::var("TARGET").as_deref() == Ok("wasm32-unknown-unknown")
        && env::var_os("CARGO_FEATURE_BROWSER").is_some()
        && env::var_os("CARGO_FEATURE_COMPILER_RUNTIME").is_some()
    {
        let object = output.join("browser-compiler-stub.o");
        // Build the slots separately so LTO does not inline their blank bodies.
        let status = std::process::Command::new(env::var_os("RUSTC").expect("Cargo's rustc"))
            .args([
                "--target",
                "wasm32-unknown-unknown",
                "--edition",
                "2024",
                "--crate-type",
                "lib",
                "--emit=obj",
                "-O",
            ])
            .arg(root.join("src/ir/aot/wasi_command/stub.rs"))
            .arg("-o")
            .arg(&object)
            .status()
            .expect("build browser compiler stubs");
        assert!(status.success(), "failed to build browser compiler stubs");
        println!("cargo:rustc-link-arg={}", object.display());
        for name in ["amber_metadata", "amber_invoke", "amber_command_effect"] {
            println!("cargo:rustc-link-arg=--export={name}");
        }
    }
    println!("cargo:rerun-if-env-changed=AMBER_Z3_STATIC_DIR");
    if env::var_os("CARGO_FEATURE_BUNDLED_Z3").is_none() {
        return;
    }
    assert_eq!(
        env::var("CARGO_CFG_TARGET_OS").as_deref(),
        Ok("linux"),
        "bundled Z3 currently targets Linux"
    );
    let directory = PathBuf::from(
        env::var_os("AMBER_Z3_STATIC_DIR")
            .expect("AMBER_Z3_STATIC_DIR must name the directory containing libz3.a"),
    );
    let archive = directory.join("libz3.a");
    assert!(archive.is_file(), "missing {}", archive.display());
    println!("cargo:rerun-if-changed={}", archive.display());
    println!("cargo:rustc-link-search=native={}", directory.display());
    println!("cargo:rustc-link-lib=static=z3");
    println!("cargo:rustc-link-lib=dylib=stdc++");
}

fn runtime_bundle(output: &Path) {
    println!("cargo:rerun-if-env-changed=AMBER_RUNTIME_BUNDLE_DIR");
    let mut source = String::from("static EMBEDDED: &[Embedded] = &[\n");
    if env::var_os("CARGO_FEATURE_APPLICATION_RUNTIME").is_none()
        && env::var_os("CARGO_FEATURE_COMMAND_RUNTIME").is_none()
        && let Some(directory) = env::var_os("AMBER_RUNTIME_BUNDLE_DIR")
    {
        let directory = PathBuf::from(directory);
        for (index, &(target, name)) in slots::RUNTIMES.iter().enumerate() {
            let template = directory.join(name);
            println!("cargo:rerun-if-changed={}", template.display());
            let bytes = fs::read(&template)
                .unwrap_or_else(|error| panic!("{}: {error}", template.display()));
            let slot = application_slot(&bytes).unwrap_or_else(|| {
                panic!(
                    "{}: expected one blank Amber application slot",
                    template.display()
                )
            });
            fs::write(
                output.join(format!("runtime-{index}.before")),
                &bytes[..slot.start],
            )
            .unwrap();
            fs::write(
                output.join(format!("runtime-{index}.after")),
                &bytes[slot.end..],
            )
            .unwrap();
            writeln!(source, "({target:?}, include_bytes!(\"runtime-{index}.before\"), include_bytes!(\"runtime-{index}.after\")),").unwrap();
        }
    }
    source.push_str("];\n");
    fs::write(output.join("runtime_bundle.rs"), source).unwrap();
}

fn application_slot(bytes: &[u8]) -> Option<std::ops::Range<usize>> {
    use slots::{APPLICATION_PREFIX, CAPACITY, SUFFIX, UNLINKED_APPLICATION, slot_size};
    let mut starts = bytes
        .windows(APPLICATION_PREFIX.len())
        .enumerate()
        .filter_map(|(start, marker)| {
            if marker != APPLICATION_PREFIX {
                return None;
            }
            let end = start.checked_add(slot_size(APPLICATION_PREFIX))?;
            let slot = bytes.get(start..end)?;
            let payload = APPLICATION_PREFIX.len() + 4;
            let initial = payload + UNLINKED_APPLICATION.len();
            let valid = slot[payload - 4..payload]
                == (UNLINKED_APPLICATION.len() as u32).to_le_bytes()
                && &slot[payload..initial] == UNLINKED_APPLICATION
                && slot.ends_with(SUFFIX)
                && slot[initial..payload + CAPACITY]
                    .iter()
                    .all(|byte| *byte == 0xff);
            valid.then_some(start..end)
        });
    let range = starts.next()?;
    starts.next().is_none().then_some(range)
}

fn sources(root: &Path, directory: &Path, files: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", directory.display());
    for entry in fs::read_dir(root.join(directory)).unwrap() {
        let entry = entry.unwrap();
        let file = directory.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            sources(root, &file, files);
        } else {
            files.push(file);
        }
    }
}
