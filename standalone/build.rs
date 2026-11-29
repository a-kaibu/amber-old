use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn main() {
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut inputs = vec![
        PathBuf::from("Cargo.lock"),
        PathBuf::from("Cargo.toml"),
        PathBuf::from("build.rs"),
    ];
    sources(&root, Path::new("src"), &mut inputs);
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
