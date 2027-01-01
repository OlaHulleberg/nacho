use super::*;
use nacho_contracts::services;

pub(super) async fn sync<H: Host>(host: &H, pass: &Pass) -> Result<(), HostError> {
    let Ok(data) = inventory::catalog(host, pass.mode != Mode::Retry).await else {
        return Ok(());
    };
    if pass.mode == Mode::Check || !data.syncing.is_empty() {
        return Ok(());
    }
    let policy = state::load(host).await?;
    let mut pending: Vec<_> = data
        .catalog
        .iter()
        .filter(|p| {
            p.status == "update_available" && policy.allows(&p.key()) && pass.selects(&p.key())
        })
        .filter(|p| {
            !data
                .sources
                .iter()
                .any(|s| s.id == p.repo_id && s.last_error.is_some())
        })
        .collect();
    if pending.is_empty() {
        return Ok(());
    }
    progress(
        host,
        "Updating plugins…".into(),
        pending.iter().map(|p| p.key()).collect(),
    )
    .await;
    let policy = state::load(host).await?;
    pending.retain(|p| policy.allows(&p.key()));
    let ids: Vec<_> = pending.iter().map(|p| &p.id).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let result = host
        .call(services::PLUGIN_REPOS, "apply_updates", json!({"ids":ids}))
        .await;
    record(host, pending, result).await
}

fn is_transient_busy(error: &HostError) -> bool {
    error.code == "busy"
        || error.message.contains("another plugin update is in progress")
        || error.message.contains("Already in progress")
}

async fn record<H: Host>(
    host: &H,
    pending: Vec<&inventory::Plugin>,
    result: Result<Value, HostError>,
) -> Result<(), HostError> {
    let mut installed = Vec::new();
    {
        let mut view = host.live().view();
        view.active.clear();
        for item in pending {
            let key = item.key();
            view.clear(&key);
            match &result {
                Err(error) if is_transient_busy(error) => {
                    view.deferred.insert(key);
                }
                Err(_) => {
                    view.failed.insert(key);
                }
                Ok(data) if data["deferred"] == true => {
                    view.deferred.insert(key);
                }
                Ok(data) => {
                    if let Some(version) = data["updated"][&item.id].as_str() {
                        installed.push((item.label().to_owned(), version.to_owned()));
                    }
                }
            }
        }
    }
    if !installed.is_empty() {
        host.live().take_launch();
        state::change(host, |st| {
            for (label, version) in installed {
                st.record(label, version, true);
            }
        })
        .await?;
    }
    Ok(())
}
