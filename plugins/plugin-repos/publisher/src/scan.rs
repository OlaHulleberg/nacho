use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::crypto::{RepoPluginEntry, sha256_hex};

mod contracts;
use contracts::{declarations, infer_category};

pub struct ScanConfig {
    pub plugins_dir: String,
    pub artifacts_dir: String,
    pub release_base_url: String,
    pub source_base_url: String,
    pub min_contracts_version: String,
    pub auth_asset_urls: BTreeMap<String, String>,
    pub auth_accept: Option<String>,
}

pub struct ScanResult {
    pub scanned: Vec<(RepoPluginEntry, String)>,
    pub active_ids: BTreeMap<String, String>,
}

pub fn scan_plugins_with_artifacts(cfg: &ScanConfig) -> Result<ScanResult, String> {
    let mut dirs = Vec::new();
    let entries = fs::read_dir(&cfg.plugins_dir)
        .map_err(|err| format!("read {}: {err}", cfg.plugins_dir))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("Cargo.toml").is_file() {
            dirs.push(path);
        }
    }
    dirs.sort();
    let mut scanned = Vec::new();
    let mut active_ids = BTreeMap::new();
    for dir in dirs {
        if let Some((id, dir_name)) = inspect_active_plugin_id(&dir)? {
            active_ids.insert(id, dir_name);
        }
        if let Some(item) = inspect_plugin_dir(&dir, cfg)? {
            scanned.push(item);
        }
    }
    Ok(ScanResult {
        scanned,
        active_ids,
    })
}

fn inspect_active_plugin_id(dir: &Path) -> Result<Option<(String, String)>, String> {
    let dir_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let cargo_toml = fs::read_to_string(dir.join("Cargo.toml"))
        .map_err(|err| format!("read Cargo.toml for {dir_name}: {err}"))?;
    if !cargo_toml.contains("cdylib") {
        return Ok(None);
    }
    let crate_name = toml_string(&cargo_toml, "name").unwrap_or_else(|| dir_name.clone());
    let manifest_src = read_manifest_sources(dir);
    let id = extract_const_str(&manifest_src, "ID").unwrap_or(crate_name);
    Ok(Some((id, dir_name)))
}

fn read_manifest_sources(dir: &Path) -> String {
    let mut combined = fs::read_to_string(dir.join("src/manifest.rs")).unwrap_or_default();
    if combined.is_empty() {
        combined = fs::read_to_string(dir.join("src/lib.rs")).unwrap_or_default();
    }
    combined
}

fn inspect_plugin_dir(
    dir: &Path,
    cfg: &ScanConfig,
) -> Result<Option<(RepoPluginEntry, String)>, String> {
    let dir_name = dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let cargo_toml = fs::read_to_string(dir.join("Cargo.toml"))
        .map_err(|err| format!("read Cargo.toml for {dir_name}: {err}"))?;
    if !cargo_toml.contains("cdylib") {
        return Ok(None);
    }
    let crate_name = toml_string(&cargo_toml, "name").unwrap_or_else(|| dir_name.to_owned());
    let artifact_name = format!("{}.wasm", crate_name.replace('-', "_"));
    let wasm_path = Path::new(&cfg.artifacts_dir).join(&artifact_name);
    if !wasm_path.is_file() {
        return Ok(None);
    }
    let bytes =
        fs::read(&wasm_path).map_err(|err| format!("read {}: {err}", wasm_path.display()))?;
    let manifest_src = read_manifest_sources(dir);
    let id = extract_const_str(&manifest_src, "ID").unwrap_or_else(|| crate_name.clone());
    let version = toml_string(&cargo_toml, "version")
        .or_else(|| extract_const_str(&manifest_src, "VERSION"))
        .unwrap_or_else(|| "0.1.0".to_owned());
    let summary = toml_string(&cargo_toml, "description").unwrap_or_default();
    let provides = declarations(&manifest_src, "provides");
    let requires = declarations(&manifest_src, "requires");
    let release_base = cfg.release_base_url.trim_end_matches('/');
    let source_base = cfg.source_base_url.trim_end_matches('/');
    let auth_wasm_url = cfg.auth_asset_urls.get(&artifact_name).cloned();
    let auth_accept = auth_wasm_url.as_ref().and_then(|_| cfg.auth_accept.clone());
    let name = extract_const_str(&manifest_src, "NAME").unwrap_or_else(|| human_name(dir_name));
    let icon = extract_plugin_svg(dir);
    let entry = RepoPluginEntry {
        id,
        name,
        version,
        summary,
        category: infer_category(&provides, &requires).to_owned(),
        provides,
        requires,
        min_contracts_version: cfg.min_contracts_version.clone(),
        wasm_url: format!("{release_base}/{artifact_name}"),
        auth_wasm_url,
        auth_accept,
        sha256: sha256_hex(&bytes),
        size_bytes: bytes.len() as u64,
        source_url: format!("{source_base}/{dir_name}"),
        icon,
    };
    Ok(Some((entry, artifact_name)))
}

fn toml_string(content: &str, key: &str) -> Option<String> {
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(key) {
            let rest = rest.trim_start();
            if let Some(after_eq) = rest.strip_prefix('=') {
                let val = after_eq.trim();
                if let Some(inner) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                    return Some(inner.to_owned());
                }
            }
        }
    }
    None
}

fn extract_const_str(src: &str, name: &str) -> Option<String> {
    let needle = format!("const {name}:");
    for line in src.lines() {
        if let Some(idx) = line.find(&needle) {
            let tail = &line[idx + needle.len()..];
            if let Some(start) = tail.find('"') {
                let after = &tail[start + 1..];
                if let Some(end) = after.find('"') {
                    return Some(after[..end].to_owned());
                }
            }
        }
    }
    None
}

fn extract_plugin_svg(dir: &Path) -> Option<String> {
    for rel in ["src/manifest.rs", "src/preset.rs", "src/lib.rs", "src/api.rs"] {
        let Ok(src) = fs::read_to_string(dir.join(rel)) else {
            continue;
        };
        if let Some(svg) = find_inline_svg(&src) {
            return Some(svg);
        }
    }
    None
}

fn find_inline_svg(src: &str) -> Option<String> {
    let start = src.find("<svg")?;
    let tail = &src[start..];
    let end = tail.find("</svg>")?;
    let svg = tail[..end + "</svg>".len()].trim();
    let lower = svg.to_ascii_lowercase();
    if lower.contains("<script") || lower.contains("javascript:") {
        return None;
    }
    Some(svg.to_owned())
}

fn human_name(dir_name: &str) -> String {
    dir_name
        .split('-')
        .filter(|part| !part.is_empty())
        .map(|part| match part {
            "ui" => "UI".to_owned(),
            "llm" => "LLM".to_owned(),
            "rpc" => "RPC".to_owned(),
            "acp" => "ACP".to_owned(),
            "openai" => "OpenAI".to_owned(),
            "openrouter" => "OpenRouter".to_owned(),
            "opencode" => "OpenCode".to_owned(),
            "deepseek" => "DeepSeek".to_owned(),
            "github" => "GitHub".to_owned(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
