use std::error::Error;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::Command;

const ARTIFACTS: &str = include_str!("../../../../../scripts/ci/wasm-artifacts.txt");

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn build_wasm(crate_dir: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let name = ARTIFACTS
        .lines()
        .filter_map(|line| line.split_once(' '))
        .find_map(|(dir, name)| (dir == crate_dir).then_some(name))
        .ok_or_else(|| format!("missing WASM test artifact for {crate_dir}"))?;
    let target = repo_root().join("target/wasm-test-builds/shared");
    let path = target
        .join("wasm32-wasip2/debug")
        .join(format!("{name}.wasm"));
    if std::env::var("NACHO_TEST_WASM_PREBUILT").as_deref() != Ok("1") {
        build_local(crate_dir, &target)?;
    }
    fs::read(&path).map_err(|err| format!("read {}: {err}", path.display()).into())
}

fn build_local(crate_dir: &str, target: &Path) -> Result<(), Box<dyn Error>> {
    fs::create_dir_all(target)?;
    let lock = File::create(target.join(".test-build.lock"))?;
    lock.lock()?;
    let output = Command::new(env!("CARGO"))
        .current_dir(repo_root())
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .env("CARGO_PROFILE_DEV_STRIP", "symbols")
        .env("CARGO_INCREMENTAL", "0")
        .args(["build", "--locked", "--lib", "--manifest-path"])
        .arg(Path::new(crate_dir).join("Cargo.toml"))
        .args(["--target", "wasm32-wasip2", "--target-dir"])
        .arg(target)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "failed to build WASM plugin {crate_dir}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    Ok(())
}
