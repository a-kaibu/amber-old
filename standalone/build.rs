use std::env;
use std::path::PathBuf;

fn main() {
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
