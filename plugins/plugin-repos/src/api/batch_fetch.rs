use std::collections::BTreeMap;

use nacho_contracts::http::HttpResponse;
use nacho_contracts::protocol::{ParallelCall, PluginArtifact};
use nacho_contracts::services;

use super::{
    VerifiedWasm, http_get_with_auth, read_contracts_version, resolve_download_url,
    verify_wasm_response,
};
use crate::auth;
use crate::catalog::{build_get_request, send_get_conditional};
use crate::crypto;
use crate::host::{Host, HostError, call_json, encode};
use crate::model::{
    InstallPluginReq, InstalledRecord, RepoAuthState, RepoPluginEntry, RepoSource,
};
use crate::store;

pub(super) struct Prepared {
    pub(super) artifact: PluginArtifact,
    pub(super) record: InstalledRecord,
    pub(super) direct: bool,
}

impl Prepared {
    pub(super) fn new(source: &RepoSource, entry: &RepoPluginEntry, wasm: VerifiedWasm) -> Self {
        Self {
            artifact: PluginArtifact {
                plugin_id: entry.id.clone(),
                version: entry.version.clone(),
                min_contracts_version: entry.min_contracts_version.clone(),
                sha256: wasm.sha256.clone(),
                wasm_base64: wasm.base64,
            },
            record: InstalledRecord {
                plugin_id: entry.id.clone(),
                version: entry.version.clone(),
                repo_id: source.id.clone(),
                repo_public_key: source.public_key.clone(),
                sha256: wasm.sha256,
            },
            direct: wasm.direct,
        }
    }
}

pub(super) struct BatchCatalog {
    sources: Vec<RepoSource>,
    indexes: BTreeMap<String, Vec<RepoPluginEntry>>,
    signed_in: BTreeMap<String, bool>,
    host_version: String,
}

pub(super) struct DownloadTarget {
    pub(super) source: RepoSource,
    pub(super) entry: RepoPluginEntry,
    pub(super) signed_in: bool,
    pub(super) url: String,
    pub(super) accept: Option<String>,
}

impl BatchCatalog {
    pub(super) async fn load<H: Host>(host: &H) -> Result<Self, HostError> {
        let sources: Vec<RepoSource> = store::load_sources(host)
            .await?
            .into_iter()
            .filter(|src| src.enabled)
            .collect();
        let host_version = read_contracts_version(host).await;
        let mut indexes = BTreeMap::new();
        let mut signed_in = BTreeMap::new();
        for source in &sources {
            if let Some(index) = store::load_index(host, &source.id).await? {
                indexes.insert(source.id.clone(), index.plugins);
            }
            let auth_ok = matches!(
                auth::compute_auth_state(host, source).await,
                RepoAuthState::SignedIn { .. }
            );
            signed_in.insert(source.id.clone(), auth_ok);
        }
        Ok(Self {
            sources,
            indexes,
            signed_in,
            host_version,
        })
    }

    pub(super) fn find(
        &self,
        plugin_id: &str,
        preferred_repo: Option<&str>,
    ) -> Result<(&RepoSource, &RepoPluginEntry), HostError> {
        for source in &self.sources {
            if let Some(wanted) = preferred_repo
                && source.id != wanted
            {
                continue;
            }
            if let Some(plugins) = self.indexes.get(&source.id)
                && let Some(entry) = plugins.iter().find(|p| p.id == plugin_id)
            {
                return Ok((source, entry));
            }
        }
        Err(HostError::new(
            "plugin_not_found",
            format!("Plugin {plugin_id} not found in enabled repositories."),
        ))
    }

    pub(super) fn build_target(
        &self,
        req: &InstallPluginReq,
        pin: Option<&InstalledRecord>,
    ) -> Result<DownloadTarget, HostError> {
        let wanted = req
            .repo_id
            .as_deref()
            .or_else(|| pin.map(|p| p.repo_id.as_str()));
        let (source, entry) = self.find(&req.plugin_id, wanted)?;
        if pin.is_some_and(|record| !record.matches_source(source)) {
            return Err(HostError::new(
                "origin_mismatch",
                format!("{} must be updated from its original repository.", entry.id),
            ));
        }
        if !crypto::is_compatible(&entry.min_contracts_version, &self.host_version) {
            return Err(HostError::new(
                "incompatible_host",
                format!(
                    "{} {} requires host contracts >= {} (current: {}).",
                    entry.name, entry.version, entry.min_contracts_version, self.host_version
                ),
            ));
        }
        let signed_in = self.signed_in.get(&source.id).copied().unwrap_or(false);
        let (url, accept) = resolve_download_url(entry, signed_in)?;
        Ok(DownloadTarget {
            source: source.clone(),
            entry: entry.clone(),
            signed_in,
            url,
            accept: accept.map(str::to_owned),
        })
    }
}

pub(super) async fn download_many<H: Host>(
    host: &H,
    targets: &[DownloadTarget],
) -> Vec<Result<HttpResponse, HostError>> {
    if targets.len() > 1
        && let Some(results) = try_parallel_downloads(host, targets).await
    {
        return results;
    }
    let mut out = Vec::with_capacity(targets.len());
    for target in targets {
        let res = http_get_with_auth(
            host,
            Some(&target.source.id),
            &target.url,
            target.accept.as_deref(),
        )
        .await;
        out.push(res);
    }
    out
}

async fn try_parallel_downloads<H: Host>(
    host: &H,
    targets: &[DownloadTarget],
) -> Option<Vec<Result<HttpResponse, HostError>>> {
    let mut calls = Vec::with_capacity(targets.len());
    for target in targets {
        let auth_header = auth::resolve_auth_header(host, &target.source.id, &target.url)
            .await
            .ok()
            .flatten();
        let req = build_get_request(
            &target.url,
            target.accept.as_deref(),
            auth_header.as_deref(),
            None,
        );
        calls.push(ParallelCall {
            service: services::HTTP.to_owned(),
            method: "request".to_owned(),
            input: encode(&req).ok()?,
        });
    }
    let raw: Vec<Result<HttpResponse, String>> =
        call_json(host, services::KERNEL_CONTROL, "call_parallel", &calls)
            .await
            .ok()?;
    if raw.len() != targets.len() {
        return None;
    }
    let mut out = Vec::with_capacity(targets.len());
    for (target, item) in targets.iter().zip(raw) {
        let res = match item {
            Ok(resp) if resp.status == 401 => retry_unauthorized(host, target, resp).await,
            Ok(resp) => Ok(resp),
            Err(message) => Err(HostError::new("http", message)),
        };
        out.push(res);
    }
    Some(out)
}

async fn retry_unauthorized<H: Host>(
    host: &H,
    target: &DownloadTarget,
    initial: HttpResponse,
) -> Result<HttpResponse, HostError> {
    if !auth::try_refresh_token(host, &target.source.id).await {
        return Ok(initial);
    }
    let refreshed = auth::resolve_auth_header(host, &target.source.id, &target.url).await?;
    send_get_conditional(
        host,
        &target.url,
        target.accept.as_deref(),
        refreshed.as_deref(),
        None,
    )
    .await
}

pub(super) fn verify_target(
    target: &DownloadTarget,
    resp: Result<HttpResponse, HostError>,
) -> Result<Prepared, HostError> {
    let wasm = verify_wasm_response(
        &target.source,
        &target.entry,
        target.signed_in,
        &target.url,
        resp?,
    )?;
    Ok(Prepared::new(&target.source, &target.entry, wasm))
}
