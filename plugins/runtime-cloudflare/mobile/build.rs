use std::{
    env,
    error::Error,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn load(path: &Path) -> Result<String> {
    println!("cargo:rerun-if-changed={}", path.display());
    Ok(fs::read_to_string(path)?)
}

fn provider_module(index: usize, dir: &Path) -> Result<String> {
    let manifest = load(&dir.join("manifest.rs"))?;
    let preset =
        load(&dir.join("preset.rs"))?.replace("use crate::manifest::", "use super::manifest::");
    Ok(format!(
        "mod plugin_{index} {{ mod manifest {{ {manifest} }} pub(super) mod preset {{ {preset} }} }}\n"
    ))
}

fn main() -> Result<()> {
    let worker = Path::new("../worker");
    let manifest = load(&worker.join("Cargo.toml"))?.parse::<toml::Table>()?;
    let dependencies = manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .ok_or("Worker dependencies not found")?;
    let mut generated = String::new();
    let mut entries = String::new();
    for (index, (name, dependency)) in dependencies.iter().enumerate() {
        if !name.starts_with("nacho-provider-") {
            continue;
        }
        let path = dependency
            .get("path")
            .and_then(toml::Value::as_str)
            .ok_or_else(|| format!("Missing local provider path for {name}"))?;
        generated.push_str(&provider_module(index, &worker.join(path).join("src"))?);
        write!(entries, "plugin_{index}::preset::preset(),")?;
    }
    writeln!(
        generated,
        "pub(super) fn presets() -> Vec<nacho_contracts::providers::ProviderPreset> {{ vec![{entries}] }}"
    )?;
    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR not set")?);
    fs::write(output.join("worker_presets.rs"), generated)?;
    Ok(())
}
