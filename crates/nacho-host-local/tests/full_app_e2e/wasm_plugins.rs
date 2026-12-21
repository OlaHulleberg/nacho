use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use base64::Engine as _;
use nacho_contracts::protocol::{PluginArtifact, PluginBatchReq, PluginLoadReq, PluginReloadReq};
use nacho_contracts::{CONTRACTS_VERSION, services};
use nacho_kernel::{Kernel, Payload};
use serde_json::Value;
use sha2::{Digest, Sha256};

static WASM_CACHE: OnceLock<Mutex<BTreeMap<&'static str, Vec<u8>>>> = OnceLock::new();

pub struct WasmPluginSpec {
    pub crate_dir: &'static str,
    pub artifact_name: &'static str,
    pub plugin_id: &'static str,
}

pub const ACP_REMOTE_WASM: WasmPluginSpec = WasmPluginSpec {
    crate_dir: "plugins/acp-remote",
    artifact_name: "nacho_acp_remote",
    plugin_id: "nacho.acp-remote",
};

pub const ACP_HARNESS_CODEX_WASM: WasmPluginSpec = WasmPluginSpec {
    crate_dir: "plugins/acp-harness-codex",
    artifact_name: "nacho_acp_harness_codex",
    plugin_id: "nacho.acp-harness-codex",
};

pub const RUNTIME_CLOUDFLARE_WASM: WasmPluginSpec = WasmPluginSpec {
    crate_dir: "plugins/runtime-cloudflare",
    artifact_name: "nacho_runtime_cloudflare",
    plugin_id: "nacho.runtime.cloudflare",
};

fn repo_root() -> Result<PathBuf, String> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "cannot resolve repo root".to_owned())
}

pub fn build_wasm_bytes(spec: &WasmPluginSpec) -> Result<Vec<u8>, String> {
    let cache = WASM_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some(bytes) = cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(spec.plugin_id)
        .cloned()
    {
        return Ok(bytes);
    }
    let root = repo_root()?;
    let manifest = root.join(spec.crate_dir).join("Cargo.toml");
    let target_dir = root.join("target").join("wasm-test-builds").join("shared");
    let output = Command::new("cargo")
        .arg("build")
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target")
        .arg("wasm32-wasip2")
        .arg("--target-dir")
        .arg(&target_dir)
        .output()
        .map_err(|e| format!("spawn cargo build for {}: {e}", spec.crate_dir))?;
    if !output.status.success() {
        return Err(format!(
            "failed to build wasm plugin {}:\n{}",
            spec.crate_dir,
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let wasm_path = target_dir
        .join("wasm32-wasip2")
        .join("debug")
        .join(format!("{}.wasm", spec.artifact_name));
    let bytes = std::fs::read(&wasm_path)
        .map_err(|e| format!("read compiled wasm {}: {e}", wasm_path.display()))?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(spec.plugin_id, bytes.clone());
    Ok(bytes)
}

pub async fn load_wasm_plugin(kernel: &Kernel, wasm_bytes: &[u8]) -> Result<Value, String> {
    let req = PluginLoadReq {
        wasm_base64: base64::engine::general_purpose::STANDARD.encode(wasm_bytes),
    };
    let payload = Payload::json(&req).map_err(|e| format!("encode load_plugin: {e}"))?;
    let out = kernel
        .call_service(services::KERNEL_CONTROL, "load_plugin", payload)
        .await
        .map_err(|e| format!("kernel_control.load_plugin failed: {e}"))?;
    out.parse_json()
        .map_err(|e| format!("parse load_plugin response: {e}"))
}

pub async fn reload_wasm_plugin(
    kernel: &Kernel,
    plugin_id: &str,
    wasm_bytes: &[u8],
) -> Result<Value, String> {
    let req = PluginReloadReq {
        plugin_id: plugin_id.to_owned(),
        wasm_base64: base64::engine::general_purpose::STANDARD.encode(wasm_bytes),
    };
    let payload = Payload::json(&req).map_err(|e| format!("encode reload_plugin: {e}"))?;
    let out = kernel
        .call_service(services::KERNEL_CONTROL, "reload_plugin", payload)
        .await
        .map_err(|e| format!("kernel_control.reload_plugin failed: {e}"))?;
    out.parse_json()
        .map_err(|e| format!("parse reload_plugin response: {e}"))
}

pub struct WasmPluginBundle {
    pub plugin_id: String,
    pub version: String,
    pub bytes: Vec<u8>,
}

fn read_crate_version(manifest: &Path) -> Result<String, String> {
    let content = std::fs::read_to_string(manifest)
        .map_err(|e| format!("read {}: {e}", manifest.display()))?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("version")
            && let Some(eq) = rest.trim_start().strip_prefix('=')
        {
            let val = eq.trim().trim_matches('"');
            if !val.is_empty() && val != "workspace" {
                return Ok(val.to_owned());
            }
        }
    }
    Ok("0.1.0".to_owned())
}

pub fn build_wasm_bundle(spec: &WasmPluginSpec) -> Result<WasmPluginBundle, String> {
    let root = repo_root()?;
    let manifest = root.join(spec.crate_dir).join("Cargo.toml");
    let version = read_crate_version(&manifest)?;
    let bytes = build_wasm_bytes(spec)?;
    Ok(WasmPluginBundle {
        plugin_id: spec.plugin_id.to_owned(),
        version,
        bytes,
    })
}

pub async fn install_wasm_batch(
    kernel: &Kernel,
    items: &[WasmPluginBundle],
) -> Result<Value, String> {
    let plugins = items
        .iter()
        .map(|bundle| PluginArtifact {
            plugin_id: bundle.plugin_id.clone(),
            version: bundle.version.clone(),
            min_contracts_version: CONTRACTS_VERSION.to_owned(),
            sha256: hex_lower(Sha256::digest(&bundle.bytes)),
            wasm_base64: base64::engine::general_purpose::STANDARD.encode(&bundle.bytes),
        })
        .collect();
    let req = PluginBatchReq {
        plugins,
        receipt: None,
        defer_if_busy: false,
    };
    let payload = Payload::json(&req).map_err(|e| format!("encode install_batch: {e}"))?;
    let out = kernel
        .call_service(services::KERNEL_CONTROL, "install_batch", payload)
        .await
        .map_err(|e| format!("kernel_control.install_batch failed: {e}"))?;
    out.parse_json()
        .map_err(|e| format!("parse install_batch response: {e}"))
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
