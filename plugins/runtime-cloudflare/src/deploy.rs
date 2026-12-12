use std::collections::BTreeMap;

use nacho_contracts::http::{HttpMultipartPart, HttpMultipartRequest, HttpRequest, HttpResponse};
#[cfg(any(not(feature = "native"), test))]
use nacho_contracts::projects::{LocalFsWriteReq, ShellRunReq, ShellRunRes};
use nacho_contracts::services;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cf_auth_store::{
    CfCredentials, api_base, extract_cf_error, is_auth_rejected, read_env_var, refresh_credentials,
    resolve_account,
};
use crate::host::{Host, HostError, call_json};
#[cfg(any(not(feature = "native"), test))]
use crate::host::call_void;
use crate::provision::{ProvisionedWorker, R2_BUCKET, WORKER_NAME};

pub(crate) const DEFAULT_BUNDLE_BASE_URL: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/cf-worker-latest";
const DEFAULT_COMPAT_DATE: &str = "2026-11-01";
const UPLOAD_TIMEOUT_MS: u64 = 120_000;
const DOWNLOAD_TIMEOUT_MS: u64 = 60_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WorkerBundleManifest {
    #[serde(default)]
    pub worker_api: u32,
    #[serde(default = "default_main_module")]
    pub main_module: String,
    #[serde(default = "default_compat_date")]
    pub compatibility_date: String,
    #[serde(default = "default_compat_flags")]
    pub compatibility_flags: Vec<String>,
    pub modules: Vec<BundleModuleSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BundleModuleSpec {
    pub name: String,
    pub asset: String,
    pub content_type: String,
}

#[derive(Debug, Clone)]
pub(crate) struct DownloadedModule {
    pub name: String,
    pub content_type: String,
    pub is_binary: bool,
    pub content: String,
}

#[derive(Debug, Clone)]
pub(crate) struct DownloadedBundle {
    pub manifest: WorkerBundleManifest,
    pub modules: Vec<DownloadedModule>,
}

fn default_main_module() -> String {
    "entry.mjs".to_owned()
}

fn default_compat_date() -> String {
    DEFAULT_COMPAT_DATE.to_owned()
}

fn default_compat_flags() -> Vec<String> {
    vec!["nodejs_compat".to_owned()]
}

pub(crate) async fn bundle_base_url<H: Host>(host: &H) -> String {
    read_env_var(host, "NACHO_CF_WORKER_BUNDLE_URL")
        .await
        .unwrap_or_else(|| DEFAULT_BUNDLE_BASE_URL.to_owned())
        .trim_end_matches('/')
        .to_owned()
}

pub(crate) async fn download_prebuilt_bundle<H: Host>(
    host: &H,
) -> Result<DownloadedBundle, HostError> {
    let base = bundle_base_url(host).await;
    let manifest_url = format!("{base}/manifest.json");
    let resp = http_get(host, &manifest_url, DOWNLOAD_TIMEOUT_MS).await?;
    if resp.status >= 400 {
        return Err(HostError::new(
            "cloudflare_bundle",
            format!("Prebuilt worker bundle unavailable (HTTP {} from {manifest_url}).", resp.status),
        ));
    }
    let manifest_body = decode_text_response(&resp, "manifest.json")?;
    let manifest: WorkerBundleManifest = serde_json::from_str(&manifest_body).map_err(|err| {
        HostError::new(
            "cloudflare_bundle",
            format!("Invalid prebuilt worker manifest.json: {err}"),
        )
    })?;
    if manifest.modules.is_empty() {
        return Err(HostError::new(
            "cloudflare_bundle",
            "Prebuilt worker manifest contains no modules.",
        ));
    }
    let mut modules = Vec::with_capacity(manifest.modules.len());
    for spec in &manifest.modules {
        modules.push(download_bundle_module(host, &base, spec).await?);
    }
    Ok(DownloadedBundle { manifest, modules })
}

async fn download_bundle_module<H: Host>(
    host: &H,
    base: &str,
    spec: &BundleModuleSpec,
) -> Result<DownloadedModule, HostError> {
    let asset_url = format!("{base}/{}", spec.asset.trim_start_matches('/'));
    let asset_resp = http_get(host, &asset_url, DOWNLOAD_TIMEOUT_MS).await?;
    if asset_resp.status >= 400 {
        return Err(HostError::new(
            "cloudflare_bundle",
            format!(
                "Failed to download worker asset `{}` (HTTP {}).",
                spec.asset, asset_resp.status
            ),
        ));
    }
    let is_binary = is_binary_module(&spec.content_type, &spec.name);
    let content = if is_binary {
        asset_resp.body
    } else {
        decode_text_response(&asset_resp, &spec.asset)?
    };
    Ok(DownloadedModule {
        name: spec.name.clone(),
        content_type: spec.content_type.clone(),
        is_binary,
        content,
    })
}

pub(crate) async fn update_via_api_with_creds<H: Host>(
    host: &H,
    mut creds: CfCredentials,
    bundle: &DownloadedBundle,
    existing_url: &str,
) -> Result<String, HostError> {
    let account = resolve_account(host, &mut creds).await?;
    let existing_bindings = fetch_existing_bindings(host, &mut creds, &account.id).await?;
    let metadata = build_update_metadata(&bundle.manifest, existing_bindings);
    upload_script_with_retry(host, &mut creds, &account.id, &metadata, &bundle.modules).await?;
    let url = resolve_workers_dev_url(host, &mut creds, &account.id)
        .await
        .unwrap_or_else(|| existing_url.to_owned());
    Ok(url)
}

pub(crate) async fn provision_via_api_with_creds<H: Host>(
    host: &H,
    mut creds: CfCredentials,
    bundle: &DownloadedBundle,
    fallback_account: String,
    api_token: String,
) -> Result<ProvisionedWorker, HostError> {
    let account = resolve_account(host, &mut creds).await?;
    let r2_ready = ensure_r2_bucket_api(host, &mut creds, &account.id).await;
    let metadata = build_provision_metadata(&bundle.manifest, r2_ready);
    let first = upload_script_with_retry(host, &mut creds, &account.id, &metadata, &bundle.modules).await;
    if let Err(err) = first {
        if r2_ready && should_retry_without_r2(&err.message) {
            let iso_meta = build_provision_metadata(&bundle.manifest, false);
            upload_script_with_retry(host, &mut creds, &account.id, &iso_meta, &bundle.modules)
                .await?;
        } else {
            return Err(err);
        }
    }
    enable_workers_subdomain(host, &mut creds, &account.id).await;
    let worker_url = resolve_workers_dev_url(host, &mut creds, &account.id)
        .await
        .ok_or_else(|| {
            HostError::new(
                "cloudflare_provision",
                "Worker deployed, but could not determine its workers.dev URL.",
            )
        })?;
    put_secret_api(host, &mut creds, &account.id, "NACHO_API_TOKEN", &api_token).await?;
    let account_label = if account.name.trim().is_empty() {
        fallback_account
    } else {
        account.name
    };
    Ok(ProvisionedWorker {
        account: account_label,
        worker_url,
        api_token,
    })
}

pub(crate) fn build_update_metadata(
    manifest: &WorkerBundleManifest,
    existing_bindings: Option<Vec<Value>>,
) -> Value {
    let bindings = merge_bindings(existing_bindings.unwrap_or_default());
    json!({
        "main_module": manifest.main_module,
        "compatibility_date": manifest.compatibility_date,
        "compatibility_flags": manifest.compatibility_flags,
        "observability": { "enabled": true },
        "bindings": bindings,
        "keep_bindings": ["secret_text"],
    })
}

pub(crate) fn build_provision_metadata(manifest: &WorkerBundleManifest, include_r2: bool) -> Value {
    let mut bindings = core_nacho_bindings();
    if include_r2 {
        bindings.push(json!({
            "type": "r2_bucket",
            "name": "NACHO_STORAGE",
            "bucket_name": R2_BUCKET
        }));
    }
    json!({
        "main_module": manifest.main_module,
        "compatibility_date": manifest.compatibility_date,
        "compatibility_flags": manifest.compatibility_flags,
        "observability": { "enabled": true },
        "bindings": bindings,
        "migrations": {
            "new_tag": "v2",
            "new_sqlite_classes": ["NachoSessionDo", "SandboxContainer"]
        }
    })
}

fn core_nacho_bindings() -> Vec<Value> {
    vec![
        json!({
            "type": "durable_object_namespace",
            "name": "NACHO_SESSION",
            "class_name": "NachoSessionDo"
        }),
        json!({
            "type": "durable_object_namespace",
            "name": "SANDBOX_CONTAINER",
            "class_name": "SandboxContainer"
        }),
        json!({
            "type": "plain_text",
            "name": "NACHO_CONTAINER_SIZE",
            "text": "2 vCPU / 8 GiB / 20 GB"
        }),
        json!({
            "type": "worker_loader",
            "name": "LOADER"
        }),
    ]
}

fn merge_bindings(existing: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = existing
        .into_iter()
        .filter(|b| b.get("type").and_then(Value::as_str) != Some("secret_text"))
        .collect();
    for required in core_nacho_bindings() {
        let Some(req_name) = required.get("name").and_then(Value::as_str) else {
            continue;
        };
        let present = out
            .iter()
            .any(|b| b.get("name").and_then(Value::as_str) == Some(req_name));
        if !present {
            out.push(required);
        }
    }
    out
}

async fn fetch_existing_bindings<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
    account_id: &str,
) -> Result<Option<Vec<Value>>, HostError> {
    let url = format!(
        "{}/accounts/{account_id}/workers/scripts/{WORKER_NAME}/settings",
        api_base(host).await
    );
    let resp = cf_json_request(host, creds, "GET", &url, None).await?;
    if resp.status == 404 {
        return Ok(None);
    }
    check_cf_success(&resp, "Failed to read existing Cloudflare Worker settings")?;
    let val: Value = serde_json::from_str(&resp.body).map_err(|err| {
        HostError::new(
            "cloudflare_provision",
            format!("Invalid Cloudflare Worker settings response: {err}"),
        )
    })?;
    let bindings = val
        .pointer("/result/bindings")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| {
            HostError::new(
                "cloudflare_provision",
                "Cloudflare Worker settings response is missing bindings.",
            )
        })?;
    Ok(Some(bindings))
}

async fn upload_script_with_retry<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
    account_id: &str,
    metadata: &Value,
    modules: &[DownloadedModule],
) -> Result<(), HostError> {
    let resp = send_script_upload(host, &creds.token, account_id, metadata, modules).await?;
    if is_auth_rejected(&resp)
        && let Some(refreshed) = refresh_credentials(host, creds).await
    {
        *creds = refreshed;
        let retry = send_script_upload(host, &creds.token, account_id, metadata, modules).await?;
        return check_cf_success(&retry, "Cloudflare Worker upload failed");
    }
    check_cf_success(&resp, "Cloudflare Worker upload failed")
}

async fn send_script_upload<H: Host>(
    host: &H,
    token: &str,
    account_id: &str,
    metadata: &Value,
    modules: &[DownloadedModule],
) -> Result<HttpResponse, HostError> {
    let mut parts = Vec::with_capacity(modules.len() + 1);
    parts.push(HttpMultipartPart {
        name: "metadata".to_owned(),
        filename: None,
        content_type: Some("application/json".to_owned()),
        body: Some(metadata.to_string()),
        body_base64: None,
    });
    for module in modules {
        let (body, body_base64) = if module.is_binary {
            (None, Some(module.content.clone()))
        } else {
            (Some(module.content.clone()), None)
        };
        parts.push(HttpMultipartPart {
            name: module.name.clone(),
            filename: Some(module.name.clone()),
            content_type: Some(module.content_type.clone()),
            body,
            body_base64,
        });
    }
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    let req = HttpMultipartRequest {
        method: "PUT".to_owned(),
        url: format!(
            "{}/accounts/{account_id}/workers/scripts/{WORKER_NAME}",
            api_base(host).await
        ),
        headers,
        parts,
        timeout_ms: Some(UPLOAD_TIMEOUT_MS),
    };
    call_json(host, services::HTTP, "request_multipart", &req).await
}

async fn ensure_r2_bucket_api<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
    account_id: &str,
) -> bool {
    let url = format!("{}/accounts/{account_id}/r2/buckets", api_base(host).await);
    let body = json!({ "name": R2_BUCKET }).to_string();
    match cf_json_request(host, creds, "POST", &url, Some(body)).await {
        Ok(resp) => resp.status < 300 || resp.status == 409,
        Err(_) => false,
    }
}

async fn enable_workers_subdomain<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
    account_id: &str,
) {
    let url = format!(
        "{}/accounts/{account_id}/workers/scripts/{WORKER_NAME}/subdomain",
        api_base(host).await
    );
    let body = json!({ "enabled": true }).to_string();
    let _ = cf_json_request(host, creds, "POST", &url, Some(body)).await;
}

async fn resolve_workers_dev_url<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
    account_id: &str,
) -> Option<String> {
    let url = format!(
        "{}/accounts/{account_id}/workers/subdomain",
        api_base(host).await
    );
    let resp = cf_json_request(host, creds, "GET", &url, None).await.ok()?;
    if resp.status >= 400 {
        return None;
    }
    let val: Value = serde_json::from_str(&resp.body).ok()?;
    let sub = val
        .pointer("/result/subdomain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    Some(format!("https://{WORKER_NAME}.{sub}.workers.dev"))
}

async fn put_secret_api<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
    account_id: &str,
    name: &str,
    value: &str,
) -> Result<(), HostError> {
    let url = format!(
        "{}/accounts/{account_id}/workers/scripts/{WORKER_NAME}/secrets",
        api_base(host).await
    );
    let body = json!({
        "name": name,
        "text": value,
        "type": "secret_text"
    })
    .to_string();
    let resp = cf_json_request(host, creds, "PUT", &url, Some(body)).await?;
    check_cf_success(&resp, "Worker deployed, but setting NACHO_API_TOKEN failed")
}

async fn cf_json_request<H: Host>(
    host: &H,
    creds: &mut CfCredentials,
    method: &str,
    url: &str,
    body: Option<String>,
) -> Result<HttpResponse, HostError> {
    let resp = send_cf_json(host, &creds.token, method, url, body.clone()).await?;
    if is_auth_rejected(&resp)
        && let Some(refreshed) = refresh_credentials(host, creds).await
    {
        *creds = refreshed;
        return send_cf_json(host, &creds.token, method, url, body).await;
    }
    Ok(resp)
}

async fn send_cf_json<H: Host>(
    host: &H,
    token: &str,
    method: &str,
    url: &str,
    body: Option<String>,
) -> Result<HttpResponse, HostError> {
    let mut headers = BTreeMap::new();
    headers.insert("authorization".to_owned(), format!("Bearer {token}"));
    if body.is_some() {
        headers.insert("content-type".to_owned(), "application/json".to_owned());
    }
    let req = HttpRequest {
        method: method.to_owned(),
        url: url.to_owned(),
        headers,
        body,
        timeout_ms: Some(30_000),
    };
    call_json(host, services::HTTP, "request", &req).await
}

async fn http_get<H: Host>(
    host: &H,
    url: &str,
    timeout_ms: u64,
) -> Result<HttpResponse, HostError> {
    let req = HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers: BTreeMap::new(),
        body: None,
        timeout_ms: Some(timeout_ms),
    };
    call_json(host, services::HTTP, "request", &req).await
}

fn check_cf_success(resp: &HttpResponse, context: &str) -> Result<(), HostError> {
    if resp.status >= 400 {
        let detail = extract_cf_error(&resp.body)
            .unwrap_or_else(|| format!("{context} (HTTP {}).", resp.status));
        return Err(HostError::new("cloudflare_provision", detail));
    }
    if let Ok(val) = serde_json::from_str::<Value>(&resp.body)
        && val.get("success").and_then(Value::as_bool) == Some(false)
    {
        let detail = extract_cf_error(&resp.body).unwrap_or_else(|| format!("{context}."));
        return Err(HostError::new("cloudflare_provision", detail));
    }
    Ok(())
}

fn is_binary_module(content_type: &str, name: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    ct.contains("wasm") || ct.contains("octet-stream") || name.ends_with(".wasm")
}

fn response_is_base64(headers: &BTreeMap<String, String>) -> bool {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_ascii_lowercase())
        .is_some_and(|ct| ct.contains("octet-stream") || ct.contains("wasm"))
}

fn decode_text_response(resp: &HttpResponse, label: &str) -> Result<String, HostError> {
    if !response_is_base64(&resp.headers) {
        return Ok(resp.body.clone());
    }
    let bytes = decode_base64(&resp.body)?;
    String::from_utf8(bytes).map_err(|err| {
        HostError::new(
            "cloudflare_bundle",
            format!("Invalid UTF-8 in downloaded `{label}`: {err}"),
        )
    })
}

fn should_retry_without_r2(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("r2") || lower.contains("paid") || lower.contains("bucket")
}

#[cfg(feature = "native")]
pub(crate) fn stage_prebuilt_bundle_dir(
    bundle: &DownloadedBundle,
) -> Result<std::path::PathBuf, HostError> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!(
        "nacho-cf-worker-bundle-{}-{stamp}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).map_err(|err| {
        HostError::new(
            "cloudflare_bundle",
            format!("Failed to create temporary bundle directory: {err}"),
        )
    })?;
    for module in &bundle.modules {
        validate_module_path(&module.name)?;
        let target = dir.join(&module.name);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                HostError::new(
                    "cloudflare_bundle",
                    format!("Failed to create directory for `{}`: {err}", module.name),
                )
            })?;
        }
        if module.is_binary {
            let bytes = decode_base64(&module.content)?;
            std::fs::write(&target, bytes)
        } else {
            std::fs::write(&target, module.content.as_bytes())
        }
        .map_err(|err| {
            HostError::new(
                "cloudflare_bundle",
                format!("Failed to write prebuilt worker module `{}`: {err}", module.name),
            )
        })?;
    }
    write_prebuilt_wrangler_configs(&dir, &bundle.manifest)?;
    Ok(dir)
}

#[cfg(feature = "native")]
fn write_prebuilt_wrangler_configs(
    dir: &std::path::Path,
    manifest: &WorkerBundleManifest,
) -> Result<(), HostError> {
    let (with_r2, isolate) = build_wrangler_configs(manifest);
    std::fs::write(dir.join("wrangler.toml"), with_r2).map_err(|err| {
        HostError::new("cloudflare_bundle", format!("Failed to write wrangler.toml: {err}"))
    })?;
    std::fs::write(dir.join("wrangler.isolate.toml"), isolate).map_err(|err| {
        HostError::new(
            "cloudflare_bundle",
            format!("Failed to write wrangler.isolate.toml: {err}"),
        )
    })?;
    Ok(())
}

fn build_wrangler_configs(manifest: &WorkerBundleManifest) -> (String, String) {
    let flags: Vec<String> = manifest
        .compatibility_flags
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect();
    let header = format!(
        "name = \"{WORKER_NAME}\"\n\
         main = \"{}\"\n\
         compatibility_date = \"{}\"\n\
         compatibility_flags = [{}]\n\n\
         [observability]\n\
         enabled = true\n\n\
         [vars]\n\
         NACHO_CONTAINER_SIZE = \"2 vCPU / 8 GiB / 20 GB\"\n\n\
         [durable_objects]\n\
         bindings = [\n\
           {{ name = \"NACHO_SESSION\", class_name = \"NachoSessionDo\" }},\n\
           {{ name = \"SANDBOX_CONTAINER\", class_name = \"SandboxContainer\" }},\n\
         ]\n\n\
         [[migrations]]\n\
         tag = \"v1\"\n\
         new_sqlite_classes = [\"NachoSessionDo\"]\n\n\
         [[migrations]]\n\
         tag = \"v2\"\n\
         new_sqlite_classes = [\"SandboxContainer\"]\n\n\
         [[worker_loaders]]\n\
         binding = \"LOADER\"\n",
        manifest.main_module,
        manifest.compatibility_date,
        flags.join(", ")
    );
    let with_r2 = format!(
        "{header}\n[[r2_buckets]]\nbinding = \"NACHO_STORAGE\"\nbucket_name = \"{R2_BUCKET}\"\n"
    );
    (with_r2, header)
}

#[cfg(any(not(feature = "native"), test))]
pub(crate) async fn stage_prebuilt_bundle_via_host<H: Host>(
    host: &H,
    bundle: &DownloadedBundle,
) -> Result<String, HostError> {
    let mktemp = ShellRunReq {
        cwd: ".".to_owned(),
        command: "mktemp -d \"${TMPDIR:-/tmp}/nacho-cf-worker-bundle.XXXXXX\"".to_owned(),
        timeout_ms: Some(10_000),
        session_id: None,
        stdin: None,
    };
    let mk_res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &mktemp).await?;
    let dir = mk_res.stdout.trim().to_owned();
    if mk_res.exit_code != 0 || dir.is_empty() {
        return Err(HostError::new(
            "cloudflare_bundle",
            "Failed to create temporary bundle directory.",
        ));
    }
    if let Err(err) = write_bundle_via_host(host, &dir, bundle).await {
        cleanup_staged_bundle_via_host(host, &dir).await;
        return Err(err);
    }
    Ok(dir)
}

#[cfg(any(not(feature = "native"), test))]
async fn write_bundle_via_host<H: Host>(
    host: &H,
    dir: &str,
    bundle: &DownloadedBundle,
) -> Result<(), HostError> {
    for module in &bundle.modules {
        validate_module_path(&module.name)?;
        if module.is_binary {
            decode_base64(&module.content)?;
            write_binary_module_via_shell(host, dir, &module.name, &module.content).await?;
        } else {
            write_text_file_via_fs(host, dir, &module.name, &module.content).await?;
        }
    }
    let (with_r2, isolate) = build_wrangler_configs(&bundle.manifest);
    write_text_file_via_fs(host, dir, "wrangler.toml", &with_r2).await?;
    write_text_file_via_fs(host, dir, "wrangler.isolate.toml", &isolate).await?;
    Ok(())
}

#[cfg(any(not(feature = "native"), test))]
async fn write_text_file_via_fs<H: Host>(
    host: &H,
    dir: &str,
    rel_path: &str,
    content: &str,
) -> Result<(), HostError> {
    let req = LocalFsWriteReq {
        root: dir.to_owned(),
        path: rel_path.to_owned(),
        content: content.to_owned(),
    };
    call_void(host, services::FS_LOCAL, "write", &req).await
}

#[cfg(any(not(feature = "native"), test))]
async fn write_binary_module_via_shell<H: Host>(
    host: &H,
    dir: &str,
    rel_path: &str,
    b64_content: &str,
) -> Result<(), HostError> {
    let quoted = shell_single_quote(rel_path);
    let cmd = format!(
        "mkdir -p \"$(dirname -- '{quoted}')\" && \
         if printf '' | base64 -d >/dev/null 2>&1; then base64 -d > '{quoted}'; \
         else base64 -D > '{quoted}'; fi"
    );
    let req = ShellRunReq {
        cwd: dir.to_owned(),
        command: cmd,
        timeout_ms: Some(15_000),
        session_id: None,
        stdin: Some(b64_content.to_owned()),
    };
    let res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &req).await?;
    if res.exit_code != 0 {
        return Err(HostError::new(
            "cloudflare_bundle",
            format!("Failed to write prebuilt worker module `{rel_path}`."),
        ));
    }
    Ok(())
}

#[cfg(any(not(feature = "native"), test))]
pub(crate) async fn cleanup_staged_bundle_via_host<H: Host>(host: &H, dir: &str) {
    let quoted = shell_single_quote(dir);
    let req = ShellRunReq {
        cwd: ".".to_owned(),
        command: format!("rm -rf -- '{quoted}'"),
        timeout_ms: Some(10_000),
        session_id: None,
        stdin: None,
    };
    let _ = call_json::<_, _, ShellRunRes>(host, services::SHELL_LOCAL, "run", &req).await;
}

#[cfg(any(not(feature = "native"), test))]
fn shell_single_quote(raw: &str) -> String {
    raw.replace('\'', "'\\''")
}

fn validate_module_path(name: &str) -> Result<(), HostError> {
    let trimmed = name.trim();
    let invalid_chars = !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'));
    let has_traversal = trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..");
    if trimmed.is_empty() || invalid_chars || has_traversal {
        return Err(HostError::new(
            "cloudflare_bundle",
            format!("Invalid module path in worker manifest: `{name}`"),
        ));
    }
    Ok(())
}

pub(crate) fn decode_base64(raw: &str) -> Result<Vec<u8>, HostError> {
    let cleaned: Vec<u8> = raw
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !cleaned.len().is_multiple_of(4) {
        return Err(HostError::new(
            "cloudflare_bundle",
            "Invalid base64 length in downloaded binary asset.",
        ));
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    for chunk in cleaned.as_chunks::<4>().0 {
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = b64_val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = b64_val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn b64_val(byte: u8) -> Result<u8, HostError> {
    match byte {
        b'A'..=b'Z' => Ok(byte - b'A'),
        b'a'..=b'z' => Ok(byte - b'a' + 26),
        b'0'..=b'9' => Ok(byte - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err(HostError::new(
            "cloudflare_bundle",
            "Invalid base64 character in downloaded binary asset.",
        )),
    }
}
