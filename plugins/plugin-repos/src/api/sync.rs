use super::*;

pub(super) async fn sync_single_source<H: Host>(host: &H, repo_id: &str) -> Result<(), HostError> {
    let sources = store::load_sources(host).await?;
    let Some(source) = sources.iter().find(|s| s.id == repo_id && s.enabled) else {
        return Ok(());
    };
    let pinned = (!source.public_key.is_empty()).then_some(source.public_key.as_str());
    let expected = pinned.is_none().then_some(source.fingerprint.as_str());
    let outcome = fetch_index_outcome(host, Some(repo_id), &source.url, pinned, expected).await;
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
    if ids.is_empty() || !store::syncing(host).await?.is_empty() {
        return build_state(host).await;
    }
    store::set_syncing(host, &ids).await?;
    let result = sync_sources(host, &ids).await;
    store::set_syncing(host, &[]).await?;
    emit_updated(host).await?;
    result?;
    let settings = store::load_settings(host).await?;
    if settings.auto_update {
        return apply_available_updates(host, true).await;
    }
    build_state(host).await
}

async fn apply_index<H: Host>(
    host: &H,
    source: &mut RepoSource,
    outcome: Result<IndexFetch, HostError>,
) -> Result<(), HostError> {
    match outcome {
        Ok(IndexFetch::Verified { index, pub_hex, fp }) => {
            source.name = index.repo.name.clone();
            source.owner = index.repo.owner.clone();
            source.description = index.repo.description.clone();
            source.public_key = pub_hex;
            source.fingerprint = fp;
            source.verified_at_secs = now();
            source.last_synced_at = Some(index.generated_at.clone());
            source.last_error = None;
            source.plugin_count = index.plugins.len();
            if index.repo.auth.is_some() {
                source.auth = index.repo.auth.clone();
            }
            store::save_index(host, &source.id, &index).await?;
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
    for id in ids {
        sync_single_source(host, id).await?;
    }
    Ok(())
}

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
        "invalid_url" => "Enter a repository address starting with HTTP or HTTPS.",
        "auth_required" => "Sign in to sync this repository.",
        "key_mismatch" | "fingerprint_mismatch" => {
            "The signing key does not match the trusted key."
        }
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
