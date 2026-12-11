use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crate::crypto::{RepoPluginEntry, sha256_hex};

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
    let version = extract_const_str(&manifest_src, "VERSION")
        .or_else(|| toml_string(&cargo_toml, "version"))
        .unwrap_or_else(|| "0.1.0".to_owned());
    let summary = toml_string(&cargo_toml, "description").unwrap_or_default();
    let provides = extract_provides(&manifest_src);
    let requires = extract_const_array(&manifest_src, "REQUIRES");
    let release_base = cfg.release_base_url.trim_end_matches('/');
    let source_base = cfg.source_base_url.trim_end_matches('/');
    let auth_wasm_url = cfg.auth_asset_urls.get(&artifact_name).cloned();
    let auth_accept = auth_wasm_url.as_ref().and_then(|_| cfg.auth_accept.clone());
    let entry = RepoPluginEntry {
        id,
        name: human_name(dir_name),
        version,
        summary,
        category: infer_category(dir_name).to_owned(),
        provides,
        requires,
        min_contracts_version: cfg.min_contracts_version.clone(),
        wasm_url: format!("{release_base}/{artifact_name}"),
        auth_wasm_url,
        auth_accept,
        sha256: sha256_hex(&bytes),
        size_bytes: bytes.len() as u64,
        source_url: format!("{source_base}/{dir_name}"),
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

fn extract_provides(src: &str) -> Vec<String> {
    let list = extract_const_array(src, "PROVIDES");
    if !list.is_empty() {
        return list;
    }
    extract_const_str(src, "SERVICE").into_iter().collect()
}

fn extract_const_array(src: &str, name: &str) -> Vec<String> {
    let needle = format!("const {name}:");
    let Some(pos) = src.find(&needle) else {
        return Vec::new();
    };
    let rest = &src[pos..];
    let Some(eq_pos) = rest.find('=') else {
        return Vec::new();
    };
    let after_eq = &rest[eq_pos + 1..];
    let Some(open) = after_eq.find('[') else {
        return Vec::new();
    };
    let inside = &after_eq[open + 1..];
    let Some(close) = inside.find(']') else {
        return Vec::new();
    };
    let block = &inside[..close];
    parse_array_tokens(block)
}

fn parse_array_tokens(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in block.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some(inner) = token.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            out.push(inner.to_owned());
        } else if let Some(svc) = resolve_service_const(token) {
            out.push(svc.to_owned());
        }
    }
    out
}

fn resolve_service_const(token: &str) -> Option<&'static str> {
    let name = token.rsplit("::").next()?;
    match name {
        "STORAGE" => Some("service.storage"),
        "HTTP" => Some("service.http"),
        "SESSION" => Some("service.session"),
        "LLM" => Some("service.llm"),
        "WORKSPACE" => Some("service.workspace"),
        "EXEC" => Some("service.exec"),
        "CODEMODE" => Some("service.codemode"),
        "LOOP" => Some("service.loop"),
        "RPC" => Some("service.rpc"),
        "UI" => Some("service.ui"),
        "KERNEL_CONTROL" => Some("service.kernel_control"),
        "RUNTIMES" => Some("service.runtimes"),
        "ACCOUNTS" => Some("service.accounts"),
        "ENV" => Some("service.env"),
        "PROVIDERS" => Some("service.providers"),
        "PROJECTS" => Some("service.projects"),
        "TOOLS" => Some("service.tools"),
        "COMMANDS" => Some("service.commands"),
        "ORCHESTRATION" => Some("service.orchestration"),
        "SWARM" => Some("service.swarm"),
        "GITHUB" => Some("service.github"),
        "FS_LOCAL" => Some("service.fs_local"),
        "SHELL_LOCAL" => Some("service.shell_local"),
        "GIT_LOCAL" => Some("service.git_local"),
        "PLUGIN_REPOS" => Some("service.plugin_repos"),
        "BROWSER_AUTH" => Some("service.browser_auth"),
        "SANDBOXES" => Some("service.sandboxes"),
        "ACP_REMOTE" => Some("service.acp_remote"),
        "APP_UPDATE" => Some("service.app_update"),
        _ => None,
    }
}

fn infer_category(dir_name: &str) -> &'static str {
    if dir_name.starts_with("provider-")
        || dir_name.starts_with("catalog-")
        || dir_name == "providers"
        || dir_name == "llm"
    {
        "providers"
    } else if dir_name.starts_with("acp-") {
        "agents"
    } else if dir_name.starts_with("runtime-") || dir_name.starts_with("sandbox-") {
        "runtimes"
    } else if dir_name.starts_with("ui-") {
        "ui"
    } else if dir_name.contains("tools") || dir_name == "github" || dir_name == "codemode" {
        "tools"
    } else {
        "core"
    }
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
