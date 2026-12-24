use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=../isolate/src/lib.rs");
    for name in [
        "fs_cmds.rs",
        "jq.rs",
        "mod.rs",
        "net.rs",
        "parser.rs",
        "tests.rs",
        "text.rs",
    ] {
        println!("cargo:rerun-if-changed=../isolate/src/shell/{name}");
    }
    println!("cargo:rerun-if-changed=../isolate/Cargo.toml");
    let out_dir = match env::var("OUT_DIR") {
        Ok(value) => PathBuf::from(value),
        Err(_) => std::process::exit(1),
    };
    let destination = out_dir.join("nacho_cf_isolate.wasm");
    if env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("wasm32") {
        let _ = fs::write(&destination, []);
        return;
    }
    build_js_vm(&out_dir);
    let worker_dir = match env::var("CARGO_MANIFEST_DIR") {
        Ok(value) => PathBuf::from(value),
        Err(_) => std::process::exit(1),
    };
    let manifest = worker_dir.join("../isolate/Cargo.toml");
    let target_dir = worker_dir.join("target/isolate");
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let status = Command::new(cargo)
        .arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target")
        .arg("wasm32-unknown-unknown")
        .arg("--release")
        .arg("--target-dir")
        .arg(&target_dir)
        .status();
    if !matches!(status, Ok(value) if value.success()) {
        eprintln!("failed to build isolate wasm module");
        std::process::exit(1);
    }
    let artifact = target_dir
        .join("wasm32-unknown-unknown")
        .join("release")
        .join("nacho_cf_isolate.wasm");
    if let Err(error) = copy_artifact(&artifact, &destination) {
        eprintln!("failed to copy isolate wasm module: {error}");
        std::process::exit(1);
    }
}

fn copy_artifact(source: &Path, destination: &Path) -> std::io::Result<()> {
    fs::copy(source, destination)?;
    Ok(())
}

fn build_js_vm(out_dir: &Path) {
    println!("cargo:rerun-if-changed=js-vm");
    println!("cargo:rerun-if-changed=../../codemode/src/javascript/runtime.js");
    let status = Command::new("node")
        .arg("js-vm/build.mjs")
        .arg(out_dir)
        .status();
    if !matches!(status, Ok(value) if value.success()) {
        eprintln!("failed to bundle QuickJS (requires node and npm)");
        std::process::exit(1);
    }
}
