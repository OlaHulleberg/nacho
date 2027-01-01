use super::*;
use nacho_contracts::protocol::ParallelCall;

async fn stored_index_matches_source<H: Host>(host: &H, source: &RepoSource) -> bool {
    if source.verified_at_secs.is_none() {
        return false;
    }
    let Ok(Some(stored)) = store::load_index(host, &source.id).await else {
        return false;
    };
    if source.public_key.trim().is_empty() {
        return source.is_unpinned() && stored.is_unsigned();
    }
    stored
        .repo
        .public_key
        .eq_ignore_ascii_case(&source.public_key)
}

async fn conditional_etag<H: Host>(host: &H, source: &RepoSource) -> Option<String> {
    let etag = source
        .etag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    if source.etag_url.as_deref() != Some(source.url.as_str()) {
        return None;
    }
    if !source
        .etag_public_key
        .as_deref()
        .is_some_and(|key| key.eq_ignore_ascii_case(&source.public_key))
    {
        return None;
    }
    stored_index_matches_source(host, source)
        .await
        .then(|| etag.to_owned())
}

pub(super) async fn sync_single_source<H: Host>(host: &H, repo_id: &str) -> Result<(), HostError> {
    let sources = store::load_sources(host).await?;
    let Some(source) = sources.iter().find(|s| s.id == repo_id && s.enabled) else {
        return Ok(());
    };
    let if_none_match = conditional_etag(host, source).await;
    let spec = IndexFetchSpec {
        repo_id: Some(repo_id),
        repo_url: &source.url,
        pinned_key: source.pinned_key(),
        expected_fp: source.expected_fingerprint(),
        if_none_match: if_none_match.as_deref(),
    };
    let outcome = fetch_index_outcome(host, &spec).await;
    let mut latest = store::load_sources(host).await?;
    if let Some(current) = latest.iter_mut().find(|s| **s == *source) {
        apply_index(host, current, outcome).await?;
        store::save_sources(host, &latest).await?;
    }
    Ok(())
}

pub(super) async fn refresh_repos<H: Host>(
    host: &H,
    req: RefreshReposReq,
) -> Result<PluginReposStateRes, HostError> {
    let sources = store::load_sources(host).await?;
    let ids: Vec<_> = sources
        .into_iter()
        .filter(|s| s.enabled && req.repo_id.as_ref().is_none_or(|id| id == &s.id))
        .map(|s| s.id)
        .collect();
    if ids.is_empty() || !host.live().syncing.ids().is_empty() {
        return build_state(host).await;
    }
    let guard = host.live().syncing.start(&ids)?;
    let result = sync_sources(host, &ids).await;
    drop(guard);
    emit_updated(host).await?;
    result?;
    build_state(host).await
}

async fn apply_index<H: Host>(
    host: &H,
    source: &mut RepoSource,
    outcome: Result<IndexFetch, HostError>,
) -> Result<(), HostError> {
    match outcome {
        Ok(IndexFetch::Verified {
            index,
            pub_hex,
            fp,
            etag,
        }) => {
            source.name = index.repo.name.clone();
            source.owner = index.repo.owner.clone();
            source.description = index.repo.description.clone();
            source.public_key = pub_hex.clone();
            source.fingerprint = fp;
            source.verified_at_secs = now();
            source.last_synced_at = Some(index.generated_at.clone());
            source.last_error = None;
            source.plugin_count = index.plugins.len();
            source.etag_url = etag.as_ref().map(|_| source.url.clone());
            source.etag_public_key = etag.as_ref().map(|_| pub_hex);
            source.etag = etag;
            if index.repo.auth.is_some() {
                source.auth = index.repo.auth.clone();
            }
            store::save_index(host, &source.id, &index).await?;
        }
        Ok(IndexFetch::NotModified { etag }) => {
            if stored_index_matches_source(host, source).await {
                source.verified_at_secs = now();
                source.last_error = None;
                if etag.is_some() {
                    source.etag = etag;
                }
            } else {
                source.last_error = Some(
                    "Could not load the index. Check the address and your connection.".to_owned(),
                );
            }
        }
        Ok(IndexFetch::AuthRequired(cfg)) => {
            source.auth = Some(cfg);
            source.last_error = Some("Authentication required — sign in to sync.".to_owned());
        }
        Err(err) => {
            source.last_error = Some(sync_error(&err).to_owned());
        }
    }
    Ok(())
}

async fn sync_sources<H: Host>(host: &H, ids: &[String]) -> Result<(), HostError> {
    emit_updated(host).await?;
    if ids.len() > 1 && sync_sources_parallel(host, ids).await? {
        return Ok(());
    }
    for id in ids {
        sync_single_source(host, id).await?;
    }
    Ok(())
}

struct PreparedSource {
    source: RepoSource,
    url: String,
    if_none_match: Option<String>,
}

async fn sync_sources_parallel<H: Host>(host: &H, ids: &[String]) -> Result<bool, HostError> {
    let sources = store::load_sources(host).await?;
    let mut prepared = Vec::new();
    let mut calls = Vec::new();
    for id in ids {
        let Some(source) = sources.iter().find(|s| s.id == *id && s.enabled) else {
            continue;
        };
        if is_direct_wasm_url(&source.url) {
            sync_single_source(host, id).await?;
            continue;
        }
        let url = index_url(&source.url);
        let auth_header = auth::resolve_auth_header(host, &source.id, &url).await?;
        let if_none_match = conditional_etag(host, source).await;
        let req = build_get_request(
            &url,
            Some("application/json"),
            auth_header.as_deref(),
            if_none_match.as_deref(),
        );
        calls.push(ParallelCall {
            service: services::HTTP.to_owned(),
            method: "request".to_owned(),
            input: encode(&req)?,
        });
        prepared.push(PreparedSource {
            source: source.clone(),
            url,
            if_none_match,
        });
    }
    if prepared.is_empty() {
        return Ok(true);
    }
    let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
        host,
        services::KERNEL_CONTROL,
        "call_parallel",
        &calls,
    )
    .await
    else {
        return Ok(false);
    };
    apply_parallel_results(host, prepared, results).await?;
    Ok(true)
}

async fn apply_parallel_results<H: Host>(
    host: &H,
    prepared: Vec<PreparedSource>,
    results: Vec<Result<Value, String>>,
) -> Result<(), HostError> {
    let mut outcomes = Vec::with_capacity(prepared.len());
    for (item, result) in prepared.into_iter().zip(results) {
        let outcome = evaluate_parallel_item(host, &item, result).await;
        outcomes.push((item.source, outcome));
    }
    let mut latest = store::load_sources(host).await?;
    let mut mutated = false;
    for (source, outcome) in outcomes {
        if let Some(current) = latest.iter_mut().find(|s| **s == source) {
            apply_index(host, current, outcome).await?;
            mutated = true;
        }
    }
    if mutated {
        store::save_sources(host, &latest).await?;
    }
    Ok(())
}

async fn evaluate_parallel_item<H: Host>(
    host: &H,
    item: &PreparedSource,
    result: Result<Value, String>,
) -> Result<IndexFetch, HostError> {
    let raw = result.map_err(|msg| HostError::new("http_error", msg))?;
    let resp: HttpResponse =
        serde_json::from_value(raw).map_err(|err| HostError::new("invalid_index", err.to_string()))?;
    let spec = IndexFetchSpec {
        repo_id: Some(&item.source.id),
        repo_url: &item.source.url,
        pinned_key: item.source.pinned_key(),
        expected_fp: item.source.expected_fingerprint(),
        if_none_match: item.if_none_match.as_deref(),
    };
    interpret_index_response(host, &spec, &item.url, resp).await
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(super) fn now() -> Option<u64> {
    None
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn now() -> Option<u64> {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|t| t.as_secs())
}

fn sync_error(err: &HostError) -> &'static str {
    match err.code.as_str() {
        "duplicate_repo" => "This repository is already listed.",
        "invalid_url" => "Enter a repository address, a GitHub owner/repo, or a direct .wasm link.",
        "auth_required" => "Sign in to sync this repository.",
        "key_mismatch" | "fingerprint_mismatch" => {
            "The signing key does not match the trusted key."
        }
        "unsigned_index" => "This repository is unsigned, but a signing key is required.",
        "invalid_signature" | "bad_signature" | "invalid_key" | "invalid_hex" => {
            "Could not verify the repository signature."
        }
        "invalid_index" | "unsupported_format" => "The repository index is invalid or unsupported.",
        _ => "Could not load the index. Check the address and your connection.",
    }
}

pub(super) async fn submit<H: Host>(host: &H, payload: Value) -> Result<UiActionRes, HostError> {
    let fields = &payload["fields"];
    let req = AddRepoReq {
        url: fields["repo_add_url"].as_str().unwrap_or_default().into(),
        fingerprint: fields["repo_add_fingerprint"].as_str().map(str::to_owned),
        name: None,
    };
    store::set_add_error(host, None).await?;
    let result = add_repo(host, req).await;
    if let Err(err) = &result {
        store::set_add_error(host, Some(sync_error(err))).await?;
        emit_updated(host).await?;
    }
    Ok(UiActionRes {
        ok: result.is_ok(),
        message: None,
        data: Value::Null,
    })
}

pub(super) async fn sync_catalog<H: Host>(
    host: &H,
    payload: Value,
) -> Result<UiActionRes, HostError> {
    let req: RefreshReposReq = decode_or_default(payload);
    let target = req.repo_id.clone();
    let state = match refresh_repos(host, req).await {
        Ok(state) => state,
        Err(err) => {
            return Ok(UiActionRes {
                ok: false,
                message: Some(err.message),
                data: Value::Null,
            });
        }
    };
    let mut selected = state
        .sources
        .iter()
        .filter(|src| src.enabled && target.as_ref().is_none_or(|id| id == &src.id))
        .peekable();
    let ok = state.syncing.is_empty()
        && selected.peek().is_some()
        && selected.all(|s| s.last_error.is_none() && s.last_synced_at.is_some());
    Ok(UiActionRes {
        ok,
        data: encode(&state)?,
        message: state.update_summary,
    })
}
