const UPDATER: &str = "service.ui.app_updater";
mod batch_fetch;
mod summary;
mod sync;
pub(crate) mod updates;

use std::collections::{BTreeMap, BTreeSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use nacho_contracts::http::HttpResponse;
use nacho_contracts::protocol::{PersistedPluginsRes, PluginRevertReq};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_contracts::{CONTRACTS_VERSION, services, topics};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{self, PollOutcome};
use crate::catalog::{
    build_get_request, header_value, index_url, send_get_conditional, verify_response,
};
use crate::crypto;
use crate::host::{Host, HostError, call_json, decode, encode};
use crate::manifest::SERVICE;
use crate::model::{
    AddRepoReq, CatalogPlugin, CatalogStatus, InstalledRecord, PluginIdReq, PluginReposStateRes,
    RefreshReposReq, RepoAuthState, RepoIdReq, RepoPluginEntry, RepoSource, SignedRepoIndex,
    StartAuthReq, ToggleRepoReq,
};
use crate::store;
use sync::{refresh_repos, sync_single_source};
use updates::{apply_available_updates, install_plugin, install_plugins, update_all};

#[derive(Debug, Default, Deserialize)]
struct KernelStatusSlim {
    #[serde(default)]
    contracts_version: String,
    #[serde(default)]
    plugins: Vec<KernelPluginSlim>,
}

#[derive(Debug, Deserialize)]
struct KernelPluginSlim {
    id: String,
    version: String,
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(HostError::new(
            "unknown_service",
            format!("unsupported call {service}.{method}"),
        ));
    }
    match method {
        "get_update_notice" | "dismiss_update_notice" => Ok(Value::Null),
        "summary" => summary::load(host).await,
        "get_state" => {
            let mut state = build_state(host).await?;
            state.update_progress = host
                .call(UPDATER, "progress", Value::Null)
                .await
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned));
            encode(&state)
        }
        "apply_updates" => {
            encode(&apply_available_updates(host, Some(decode(input["ids"].clone())?)).await?)
        }
        "operations" => operations(host).await,
        "update_inventory" => encode(&build_state(host).await?),
        "refresh_inventory" | "refresh_repos" => {
            encode(&refresh_repos(host, decode_or_default(input)).await?)
        }
        "install_plugin" | "update_plugin" => {
            encode(&install_plugin(host, decode(input)?, method).await?)
        }
        "install_plugins" => encode(&install_plugins(host, decode(input)?).await?),
        "update_all" => encode(&update_all(host).await?),
        "revert_plugin" => encode(&revert_plugin(host, decode(input)?).await?),
        "ui_action" => encode(&ui_action(host, decode(input)?).await?),
        _ => dispatch_sources(host, service, method, input).await,
    }
}

async fn operations<H: Host>(host: &H) -> Result<Value, HostError> {
    let receipt = encode(&store::load_installed(host).await?)?;
    let mut activity = live_operations(host);
    #[cfg(target_arch = "wasm32")]
    if let Ok(shared) = host
        .call(services::KERNEL_CONTROL, "call_progress", Value::Null)
        .await
        && shared.is_object()
    {
        activity = shared;
    }
    activity["revision"] = json!(crypto::sha256_hex(receipt.to_string().as_bytes()));
    Ok(activity)
}

fn live_operations(host: &impl Host) -> Value {
    json!({"updating":host.live().updating.ids(),"syncing":host.live().syncing.ids()})
}

async fn dispatch_sources<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    match method {
        "add_repo" => encode(&add_repo(host, decode(input)?).await?),
        "remove_repo" => encode(&remove_repo(host, decode(input)?).await?),
        "toggle_repo" => encode(&toggle_repo(host, decode(input)?).await?),
        "start_auth" => encode(&start_auth(host, decode(input)?).await?),
        "poll_auth" => encode(&poll_auth(host, decode(input)?).await?),
        "cancel_auth" => encode(&cancel_auth(host, decode(input)?).await?),
        "sign_out_repo" => encode(&sign_out_repo(host, decode(input)?).await?),
        _ => Err(HostError::new(
            "unknown_method",
            format!("unsupported call {service}.{method}"),
        )),
    }
}

async fn ui_action<H: Host>(host: &H, req: UiActionReq) -> Result<UiActionRes, HostError> {
    match req.action_id.as_str() {
        "submit_repository" => sync::submit(host, req.payload).await,
        "add_repo" => run_action(
            add_repo(host, decode(req.payload)?).await,
            "Repository added.",
        ),
        "remove_repo" => run_action(
            remove_repo(host, decode(req.payload)?).await,
            "Repository removed.",
        ),
        "toggle_repo" => run_action(
            toggle_repo(host, decode(req.payload)?).await,
            "Repository updated.",
        ),
        "refresh_repos" => sync::sync_catalog(host, req.payload).await,
        "install_plugin" | "update_plugin" => run_action(
            install_plugin(host, decode(req.payload)?, &req.action_id).await,
            "Plugin installed live.",
        ),
        "update_all" => run_action(update_all(host).await, "Plugins updated live."),
        "revert_plugin" => run_action(
            revert_plugin(host, decode(req.payload)?).await,
            "Plugin override cleared.",
        ),
        "start_auth" => run_action(
            start_auth(host, decode(req.payload)?).await,
            "Authentication started.",
        ),
        "poll_auth" => run_action(
            poll_auth(host, decode(req.payload)?).await,
            "Checked authentication status.",
        ),
        "cancel_auth" => run_action(
            cancel_auth(host, decode(req.payload)?).await,
            "Authentication cancelled.",
        ),
        "sign_out_repo" => run_action(
            sign_out_repo(host, decode(req.payload)?).await,
            "Signed out of repository.",
        ),
        other => Ok(UiActionRes {
            ok: false,
            message: Some(format!("unsupported action {other}")),
            data: Value::Null,
        }),
    }
}

fn run_action<T: serde::Serialize>(
    result: Result<T, HostError>,
    ok_message: &str,
) -> Result<UiActionRes, HostError> {
    match result {
        Ok(value) => {
            let data = encode(&value)?;
            Ok(UiActionRes {
                ok: true,
                message: Some(
                    data["update_summary"]
                        .as_str()
                        .unwrap_or(ok_message)
                        .to_owned(),
                ),
                data,
            })
        }
        Err(err) => Ok(UiActionRes {
            ok: false,
            message: Some(err.message),
            data: Value::Null,
        }),
    }
}

async fn add_repo<H: Host>(host: &H, req: AddRepoReq) -> Result<PluginReposStateRes, HostError> {
    let url = normalize_repo_url(&req.url)?;
    let mut sources = store::load_sources(host).await?;
    if sources.iter().any(|src| src.url.eq_ignore_ascii_case(&url)) {
        return Err(HostError::new(
            "duplicate_repo",
            format!("Repository {url} is already added."),
        ));
    }
    let repo_id = derive_repo_id(&url, &sources);
    let expected_fp = req
        .fingerprint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let custom_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let outcome = fetch_index_outcome(
        host,
        &IndexFetchSpec {
            repo_id: None,
            repo_url: &url,
            pinned_key: None,
            expected_fp,
            if_none_match: None,
        },
    )
    .await?;
    let meta = NewRepoMeta {
        repo_id,
        url,
        custom_name,
        expected_fp: expected_fp.map(str::to_owned),
    };
    let source = build_added_source(host, meta, outcome).await?;
    sources.push(source);
    store::save_sources(host, &sources).await?;
    emit_updated(host).await?;
    build_state(host).await
}

struct NewRepoMeta {
    repo_id: String,
    url: String,
    custom_name: Option<String>,
    expected_fp: Option<String>,
}

fn build_auth_required_source(
    meta: NewRepoMeta,
    auth_cfg: crate::model::RepoAuthConfig,
) -> RepoSource {
    RepoSource {
        id: meta.repo_id.clone(),
        name: meta
            .custom_name
            .or_else(|| auth::extract_url_host(&meta.url))
            .unwrap_or(meta.repo_id),
        owner: String::new(),
        description: "Sign in to load signed plugin catalog.".to_owned(),
        url: meta.url,
        enabled: true,
        public_key: String::new(),
        fingerprint: meta.expected_fp.unwrap_or_default(),
        verified_at_secs: None,
        last_synced_at: None,
        last_error: None,
        plugin_count: 0,
        auth: Some(auth_cfg),
        auth_state: RepoAuthState::SignedOut,
        etag: None,
        etag_url: None,
        etag_public_key: None,
    }
}

async fn build_added_source<H: Host>(
    host: &H,
    meta: NewRepoMeta,
    outcome: IndexFetch,
) -> Result<RepoSource, HostError> {
    match outcome {
        IndexFetch::Verified {
            index,
            pub_hex,
            fp,
            etag,
        } => {
            let auth_cfg = index.repo.auth.clone();
            let auth_state = if auth_cfg.as_ref().is_some_and(|c| !c.methods.is_empty()) {
                RepoAuthState::SignedOut
            } else {
                RepoAuthState::None
            };
            let etag_url = etag.as_ref().map(|_| meta.url.clone());
            let etag_public_key = etag.as_ref().map(|_| pub_hex.clone());
            let src = RepoSource {
                id: meta.repo_id.clone(),
                name: meta.custom_name.unwrap_or_else(|| index.repo.name.clone()),
                owner: index.repo.owner.clone(),
                description: index.repo.description.clone(),
                url: meta.url,
                enabled: true,
                public_key: pub_hex,
                fingerprint: fp,
                verified_at_secs: sync::now(),
                last_synced_at: Some(index.generated_at.clone()),
                last_error: None,
                plugin_count: index.plugins.len(),
                auth: auth_cfg,
                auth_state,
                etag,
                etag_url,
                etag_public_key,
            };
            store::save_index(host, &meta.repo_id, &index).await?;
            Ok(src)
        }
        IndexFetch::NotModified { .. } => Err(HostError::new(
            "http_status",
            format!("HTTP 304 fetching {}", index_url(&meta.url)),
        )),
        IndexFetch::AuthRequired(auth_cfg) => Ok(build_auth_required_source(meta, auth_cfg)),
    }
}

async fn remove_repo<H: Host>(host: &H, req: RepoIdReq) -> Result<PluginReposStateRes, HostError> {
    let mut sources = store::load_sources(host).await?;
    let before = sources.len();
    sources.retain(|src| src.id != req.repo_id);
    if sources.len() == before {
        return Err(HostError::new(
            "unknown_repo",
            format!("Unknown repository {}", req.repo_id),
        ));
    }
    store::save_sources(host, &sources).await?;
    let _ = store::delete_index(host, &req.repo_id).await;
    let _ = auth::sign_out(host, &req.repo_id).await;
    emit_updated(host).await?;
    build_state(host).await
}

async fn toggle_repo<H: Host>(
    host: &H,
    req: ToggleRepoReq,
) -> Result<PluginReposStateRes, HostError> {
    let mut sources = store::load_sources(host).await?;
    let Some(target) = sources.iter_mut().find(|src| src.id == req.repo_id) else {
        return Err(HostError::new(
            "unknown_repo",
            format!("Unknown repository {}", req.repo_id),
        ));
    };
    target.enabled = req.enabled;
    store::save_sources(host, &sources).await?;
    emit_updated(host).await?;
    build_state(host).await
}

async fn start_auth<H: Host>(
    host: &H,
    req: StartAuthReq,
) -> Result<PluginReposStateRes, HostError> {
    let sources = store::load_sources(host).await?;
    let source = sources
        .iter()
        .find(|src| src.id == req.repo_id)
        .cloned()
        .ok_or_else(|| {
            HostError::new(
                "unknown_repo",
                format!("Unknown repository {}", req.repo_id),
            )
        })?;
    let state = auth::start_auth(host, &source, req.method_index).await?;
    if matches!(state, RepoAuthState::SignedIn { .. }) {
        let _ = sync_single_source(host, &req.repo_id).await;
    }
    emit_updated(host).await?;
    build_state(host).await
}

async fn poll_auth<H: Host>(host: &H, req: RepoIdReq) -> Result<PluginReposStateRes, HostError> {
    match auth::poll_device_auth(host, &req.repo_id).await? {
        PollOutcome::StillPending => {
            return Err(HostError::new(
                "authorization_pending",
                "Still waiting for browser approval — approve in your browser, then click Complete sign-in again.",
            ));
        }
        PollOutcome::SignedIn => {
            let _ = sync_single_source(host, &req.repo_id).await;
        }
    }
    emit_updated(host).await?;
    build_state(host).await
}

async fn cancel_auth<H: Host>(host: &H, req: RepoIdReq) -> Result<PluginReposStateRes, HostError> {
    let _ = store::delete_pending_device(host, &req.repo_id).await;
    emit_updated(host).await?;
    build_state(host).await
}

async fn sign_out_repo<H: Host>(
    host: &H,
    req: RepoIdReq,
) -> Result<PluginReposStateRes, HostError> {
    auth::sign_out(host, &req.repo_id).await?;
    emit_updated(host).await?;
    build_state(host).await
}

async fn revert_plugin<H: Host>(
    host: &H,
    req: PluginIdReq,
) -> Result<PluginReposStateRes, HostError> {
    let revert = PluginRevertReq {
        plugin_id: req.plugin_id.clone(),
    };
    let _ = host
        .call(services::KERNEL_CONTROL, "revert_plugin", encode(&revert)?)
        .await?;
    let mut installed = store::load_installed(host).await?;
    installed.remove(&req.plugin_id);
    store::save_installed(host, &installed).await?;
    emit_updated(host).await?;
    build_state(host).await
}

fn resolve_download_url(
    entry: &RepoPluginEntry,
    signed_in: bool,
) -> Result<(String, Option<&str>), HostError> {
    let (url, accept) = match entry.auth_wasm_url.as_deref().filter(|_| signed_in) {
        Some(auth_url) => (auth_url.trim(), entry.auth_accept.as_deref()),
        None => (entry.wasm_url.trim(), None),
    };
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(HostError::new(
            "invalid_url",
            format!("invalid wasm url: {url}"),
        ));
    }
    Ok((url.to_owned(), accept))
}

fn verify_wasm_response(
    source: &RepoSource,
    entry: &RepoPluginEntry,
    signed_in: bool,
    url: &str,
    resp: HttpResponse,
) -> Result<String, HostError> {
    if !(200..300).contains(&resp.status) {
        if matches!(resp.status, 401 | 403 | 404)
            && !signed_in
            && source.auth.as_ref().is_some_and(|c| !c.methods.is_empty())
        {
            return Err(HostError::new(
                "auth_required",
                format!(
                    "Sign in to {} in the Repositories tab to download {}.",
                    source.name, entry.name
                ),
            ));
        }
        return Err(HostError::new(
            "http_status",
            format!("HTTP {} fetching {url}", resp.status),
        ));
    }
    let trimmed = resp.body.trim();
    let bytes = STANDARD
        .decode(trimmed)
        .map_err(|err| HostError::new("invalid_wasm_body", err.to_string()))?;
    crypto::verify_sha256(&bytes, &entry.sha256)?;
    Ok(trimmed.to_owned())
}

async fn download_verified_wasm<H: Host>(
    host: &H,
    source: &RepoSource,
    entry: &RepoPluginEntry,
) -> Result<String, HostError> {
    let signed_in = matches!(
        auth::compute_auth_state(host, source).await,
        RepoAuthState::SignedIn { .. }
    );
    let (url, accept) = resolve_download_url(entry, signed_in)?;
    let resp = http_get_with_auth(host, Some(&source.id), &url, accept).await?;
    verify_wasm_response(source, entry, signed_in, &url, resp)
}

enum IndexFetch {
    Verified {
        index: Box<SignedRepoIndex>,
        pub_hex: String,
        fp: String,
        etag: Option<String>,
    },
    NotModified {
        etag: Option<String>,
    },
    AuthRequired(crate::model::RepoAuthConfig),
}

struct IndexFetchSpec<'a> {
    repo_id: Option<&'a str>,
    repo_url: &'a str,
    pinned_key: Option<&'a str>,
    expected_fp: Option<&'a str>,
    if_none_match: Option<&'a str>,
}

async fn fetch_index_outcome<H: Host>(
    host: &H,
    spec: &IndexFetchSpec<'_>,
) -> Result<IndexFetch, HostError> {
    let url = index_url(spec.repo_url);
    let resp = http_get_with_auth_conditional(
        host,
        spec.repo_id,
        &url,
        Some("application/json"),
        spec.if_none_match,
    )
    .await?;
    interpret_index_response(host, spec, &url, resp).await
}

async fn interpret_index_response<H: Host>(
    host: &H,
    spec: &IndexFetchSpec<'_>,
    url: &str,
    mut resp: HttpResponse,
) -> Result<IndexFetch, HostError> {
    if resp.status == 401
        && let Some(id) = spec.repo_id
        && auth::try_refresh_token(host, id).await
    {
        let refreshed = auth::resolve_auth_header(host, id, url).await?;
        resp = send_get_conditional(
            host,
            url,
            Some("application/json"),
            refreshed.as_deref(),
            spec.if_none_match,
        )
        .await?;
    }
    if resp.status == 401 {
        if let Some(cfg) = auth::discover_from_401(host, spec.repo_url, &resp.headers).await {
            return Ok(IndexFetch::AuthRequired(cfg));
        }
        return Err(HostError::new(
            "auth_required",
            format!("HTTP 401 fetching {url} (no RFC 9728 auth metadata found)."),
        ));
    }
    let etag = header_value(&resp.headers, "etag");
    if resp.status == 304 && spec.if_none_match.is_some() {
        return Ok(IndexFetch::NotModified { etag });
    }
    let (index, pub_hex, fp) = verify_response(url, resp, spec.pinned_key, spec.expected_fp)?;
    Ok(IndexFetch::Verified {
        index: Box::new(index),
        pub_hex,
        fp,
        etag,
    })
}

async fn http_get_with_auth<H: Host>(
    host: &H,
    repo_id: Option<&str>,
    url: &str,
    accept: Option<&str>,
) -> Result<HttpResponse, HostError> {
    http_get_with_auth_conditional(host, repo_id, url, accept, None).await
}

async fn http_get_with_auth_conditional<H: Host>(
    host: &H,
    repo_id: Option<&str>,
    url: &str,
    accept: Option<&str>,
    if_none_match: Option<&str>,
) -> Result<HttpResponse, HostError> {
    let auth_header = match repo_id {
        Some(id) => auth::resolve_auth_header(host, id, url).await?,
        None => None,
    };
    let resp = send_get_conditional(host, url, accept, auth_header.as_deref(), if_none_match).await?;
    if resp.status == 401
        && let Some(id) = repo_id
        && auth::try_refresh_token(host, id).await
    {
        let refreshed = auth::resolve_auth_header(host, id, url).await?;
        return send_get_conditional(host, url, accept, refreshed.as_deref(), if_none_match).await;
    }
    Ok(resp)
}

async fn find_catalog_entry<H: Host>(
    host: &H,
    plugin_id: &str,
    preferred_repo: Option<&str>,
) -> Result<(RepoSource, RepoPluginEntry), HostError> {
    let sources = store::load_sources(host).await?;
    for source in sources.into_iter().filter(|src| src.enabled) {
        if let Some(wanted) = preferred_repo
            && source.id != wanted
        {
            continue;
        }
        if let Some(index) = store::load_index(host, &source.id).await?
            && let Some(entry) = index.plugins.into_iter().find(|p| p.id == plugin_id)
        {
            return Ok((source, entry));
        }
    }
    Err(HostError::new(
        "plugin_not_found",
        format!("Plugin {plugin_id} not found in enabled repositories."),
    ))
}

async fn build_state<H: Host>(host: &H) -> Result<PluginReposStateRes, HostError> {
    let mut sources = store::load_sources(host).await?;
    for source in &mut sources {
        source.auth_state = auth::compute_auth_state(host, source).await;
    }

    let installed_records = store::load_installed(host).await?;
    let status = read_kernel_status(host).await;
    let persisted = read_persisted_ids(host).await;
    let host_version = if status.contracts_version.trim().is_empty() {
        CONTRACTS_VERSION.to_owned()
    } else {
        status.contracts_version
    };
    let ctx = CatalogContext {
        live_versions: status
            .plugins
            .into_iter()
            .map(|p| (p.id, p.version))
            .collect(),
        installed_records,
        persisted,
        host_version: host_version.clone(),
    };
    let catalog = merge_catalog(host, &mut sources, &ctx).await?;
    let updates_available = catalog
        .iter()
        .filter(|item| item.status == CatalogStatus::UpdateAvailable)
        .count();
    summary::save(host, updates_available).await;
    let updating_plugins = host.live().updating.ids();
    Ok(PluginReposStateRes {
        action_plugin: crate::manifest::ID.to_owned(),
        syncing: host.live().syncing.ids(),
        add_error: store::add_error(host).await?,
        sources,
        catalog,
        deferred: false,
        updated: BTreeMap::new(),
        contracts_version: host_version,
        updates_available,
        updating_plugins,
        update_summary: None,
        update_progress: None,
    })
}

struct CatalogContext {
    live_versions: BTreeMap<String, String>,
    installed_records: BTreeMap<String, InstalledRecord>,
    persisted: BTreeSet<String>,
    host_version: String,
}

async fn merge_catalog<H: Host>(
    host: &H,
    sources: &mut [RepoSource],
    ctx: &CatalogContext,
) -> Result<Vec<CatalogPlugin>, HostError> {
    let mut by_id: BTreeMap<String, CatalogPlugin> = BTreeMap::new();
    for source in sources.iter_mut().filter(|src| src.enabled) {
        let Some(index) = store::load_index(host, &source.id).await? else {
            source.verified_at_secs = None;
            source.last_synced_at = None;
            continue;
        };
        for entry in index.plugins {
            if ctx
                .installed_records
                .get(&entry.id)
                .is_some_and(|record| !record.matches_source(source))
            {
                continue;
            }
            let candidate = build_catalog_item(entry, source, ctx);
            let replace = by_id
                .get(&candidate.id)
                .is_none_or(|existing| crypto::is_newer(&candidate.version, &existing.version));
            if replace {
                by_id.insert(candidate.id.clone(), candidate);
            }
        }
    }
    Ok(by_id.into_values().collect())
}

fn build_catalog_item(
    entry: RepoPluginEntry,
    source: &RepoSource,
    ctx: &CatalogContext,
) -> CatalogPlugin {
    let installed_version = ctx
        .installed_records
        .get(&entry.id)
        .filter(|_| ctx.persisted.contains(&entry.id))
        .map(|rec| rec.version.clone())
        .or_else(|| ctx.live_versions.get(&entry.id).cloned());
    let compatible = crypto::is_compatible(&entry.min_contracts_version, &ctx.host_version);
    let status = if !compatible {
        CatalogStatus::Incompatible
    } else if let Some(current) = installed_version.as_deref() {
        let sha_changed = ctx.persisted.contains(&entry.id)
            && ctx
                .installed_records
                .get(&entry.id)
                .is_some_and(|rec| !rec.sha256.eq_ignore_ascii_case(&entry.sha256));
        if crypto::is_newer(&entry.version, current) || (entry.version == current && sha_changed) {
            CatalogStatus::UpdateAvailable
        } else {
            CatalogStatus::Installed
        }
    } else {
        CatalogStatus::Available
    };
    let persisted_wasm = ctx.persisted.contains(&entry.id);
    CatalogPlugin {
        id: entry.id,
        name: entry.name,
        version: entry.version,
        summary: entry.summary,
        category: entry.category,
        provides: entry.provides,
        requires: entry.requires,
        min_contracts_version: entry.min_contracts_version,
        wasm_url: entry.wasm_url,
        sha256: entry.sha256,
        size_bytes: entry.size_bytes,
        source_url: entry.source_url,
        repo_id: source.id.clone(),
        repo_name: source.name.clone(),
        repo_owner: source.owner.clone(),
        installed_version,
        status,
        persisted_wasm,
        icon: entry.icon,
    }
}

async fn read_kernel_status<H: Host>(host: &H) -> KernelStatusSlim {
    host.call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
        .ok()
        .and_then(|val| serde_json::from_value(val).ok())
        .unwrap_or_default()
}

async fn read_contracts_version<H: Host>(host: &H) -> String {
    let status = read_kernel_status(host).await;
    if status.contracts_version.trim().is_empty() {
        CONTRACTS_VERSION.to_owned()
    } else {
        status.contracts_version
    }
}

async fn read_persisted_ids<H: Host>(host: &H) -> BTreeSet<String> {
    host.call(services::KERNEL_CONTROL, "list_persisted", Value::Null)
        .await
        .ok()
        .and_then(|val| serde_json::from_value::<PersistedPluginsRes>(val).ok())
        .map(|res| res.plugins.into_iter().map(|p| p.plugin_id).collect())
        .unwrap_or_default()
}

fn normalize_repo_url(raw: &str) -> Result<String, HostError> {
    let trimmed = raw.trim().trim_end_matches('/');
    let stripped = trimmed.strip_suffix("/index.json").unwrap_or(trimmed);
    if !stripped.starts_with("https://") && !stripped.starts_with("http://") {
        return Err(HostError::new(
            "invalid_url",
            "Repository URL must start with https:// or http://",
        ));
    }
    Ok(stripped.to_owned())
}

fn derive_repo_id(url: &str, existing: &[RepoSource]) -> String {
    let host_part = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("repo");
    let base: String = host_part
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let clean = base.trim_matches('-').to_owned();
    let base_id = if clean.is_empty() {
        "repo".to_owned()
    } else {
        clean
    };
    if !existing.iter().any(|src| src.id == base_id) {
        return base_id;
    }
    let hash = crypto::sha256_hex(url.as_bytes());
    format!("{base_id}-{}", &hash[..6])
}

fn decode_or_default<T: serde::de::DeserializeOwned + Default>(value: Value) -> T {
    serde_json::from_value(value).unwrap_or_default()
}

async fn emit_progress<H: Host>(host: &H) -> Result<(), HostError> {
    #[cfg(target_arch = "wasm32")]
    {
        let request = nacho_contracts::protocol::CallProgressReq {
            value: Some(live_operations(host)),
            ..Default::default()
        };
        let _ = crate::host::call_void(
            host,
            services::KERNEL_CONTROL,
            "set_call_progress",
            &request,
        )
        .await;
    }
    emit_updated(host).await
}

async fn emit_updated<H: Host>(host: &H) -> Result<(), HostError> {
    summary::invalidate(host).await;
    host.emit(topics::UI_UPDATED, json!({ "kind": "plugin_repos" }))
        .await
}
