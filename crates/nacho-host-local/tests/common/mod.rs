use std::collections::HashMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

type CacheKey = (String, String, String, Vec<String>);

static BUILT_CACHE: OnceLock<Mutex<HashMap<CacheKey, Vec<u8>>>> = OnceLock::new();

fn repo_root() -> Result<PathBuf, Box<dyn Error>> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve repo root".into())
}

pub fn build_wasm_plugin(
    crate_dir: &str,
    artifact_name: &str,
    out_tag: &str,
) -> Result<Vec<u8>, Box<dyn Error>> {
    build_wasm(crate_dir, artifact_name, out_tag, "debug", &[])
}

pub fn build_wasm(
    crate_dir: &str,
    artifact_name: &str,
    _out_tag: &str,
    profile: &str,
    flags: &[&str],
) -> Result<Vec<u8>, Box<dyn Error>> {
    let key: CacheKey = (
        crate_dir.to_owned(),
        artifact_name.to_owned(),
        profile.to_owned(),
        flags.iter().map(|s| (*s).to_owned()).collect(),
    );
    let cache = BUILT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(bytes) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(bytes);
    }

    let root = repo_root()?;
    let manifest = root.join(crate_dir).join("Cargo.toml");
    let target_dir = root.join("target").join("wasm-test-builds").join("shared");

    let output = Command::new("cargo")
        .arg("build")
        .args(flags)
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--target-dir")
        .arg(&target_dir)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "failed to build wasm plugin {crate_dir}:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    let wasm_path = target_dir
        .join("wasm32-wasip2")
        .join(profile)
        .join(format!("{artifact_name}.wasm"));
    let bytes = std::fs::read(&wasm_path)?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, bytes.clone());
    Ok(bytes)
}
