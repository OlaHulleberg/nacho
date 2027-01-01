use super::*;
use crate::managed::{self, Entry};
use nacho_contracts::managed_updates::{ManagedUpdateOutcome as Outcome, UpdateStatus};

pub(super) async fn reconcile<H: Host>(host: &H, pass: &mut Pass) -> Result<(), HostError> {
    let owner = match &pass.mode {
        Mode::Components(_, owner) => owner.clone(),
        _ => None,
    };
    let launch = if matches!(pass.mode, Mode::Startup | Mode::ReconcileComponents) {
        host.live().take_launch()
    } else {
        None
    };
    let mut entries = if let Some(items) = launch.filter(|items| !items.is_empty()) {
        items
    } else {
        managed::list(host, false, owner.as_deref()).await
    };
    let remote: Vec<Entry> = entries
        .extract_if(.., |entry| entry.item.remote_auto_update == Some(true))
        .collect();
    entries.retain(|entry| entry.item.remote_auto_update.is_none());
    if entries.is_empty() && remote.is_empty() {
        return Ok(());
    }
    progress(host, "Checking managed components…".into(), BTreeSet::new()).await;
    for entry in entries.iter().filter(|e| e.item.category == "Runtime") {
        process(host, pass, entry).await?;
    }
    if !pass.report.updated.is_empty() {
        entries = managed::list(host, false, owner.as_deref()).await;
        entries.retain(|entry| entry.item.remote_auto_update.is_none());
    }
    for entry in entries.iter().filter(|e| e.item.category != "Runtime") {
        process(host, pass, entry).await?;
    }
    check_remote(host, pass, &remote).await;
    Ok(())
}

async fn check_remote<H: Host>(host: &H, pass: &Pass, remote: &[Entry]) {
    for entry in remote {
        if pass.selects(&entry.key()) && entry.eligible() {
            let _ = managed::request(host, entry, "check", true).await;
        }
    }
}

pub(super) async fn apply_available<H: Host>(host: &H, pass: &mut Pass) -> Result<(), HostError> {
    let mut entries = managed::list(host, false, None).await;
    entries.retain(|entry| entry.item.remote_auto_update.is_none());
    let failed = host.live().view().failed.clone();
    for entry in &entries {
        let key = entry.key();
        if !entry.eligible()
            || !entry.item.can_apply
            || entry.item.status != UpdateStatus::Available
        {
            continue;
        }
        if failed.contains(&key) || !pass.selects(&key) {
            continue;
        }
        let result = apply_ready(host, entry, true).await;
        record(host, &mut pass.report, entry, result);
    }
    Ok(())
}

async fn process<H: Host>(host: &H, pass: &mut Pass, entry: &Entry) -> Result<(), HostError> {
    let key = entry.key();
    if !pass.selects(&key) || !entry.eligible() {
        return Ok(());
    }
    let result = check_and_apply(host, entry).await;
    record(host, &mut pass.report, entry, result);
    Ok(())
}

fn record<H: Host>(host: &H, report: &mut Report, entry: &Entry, result: Result<Outcome, String>) {
    let key = entry.key();
    let label = entry.item.label.clone();
    let mut view = host.live().view();
    view.active.clear();
    view.failed.remove(&key);
    view.deferred.remove(&key);
    match result {
        Ok(Outcome::Applied) => report.updated.push(label),
        Ok(Outcome::DeferredBusy) => {
            view.deferred.insert(key);
            report.deferred.push(label);
        }
        Err(error) => {
            view.failed.insert(key);
            report.failed.push(format!("{label}: {error}"));
        }
        _ => {}
    }
}

async fn check_and_apply<H: Host>(host: &H, entry: &Entry) -> Result<Outcome, String> {
    progress(
        host,
        format!("Checking {}…", entry.item.label),
        BTreeSet::new(),
    )
    .await;
    let checked = managed::request(host, entry, "check", false).await?;
    if checked != Outcome::Applied {
        return Ok(checked);
    }
    let Some(fresh) = managed::fresh(host, entry).await? else {
        return Ok(Outcome::Skipped);
    };
    if fresh.item.status == UpdateStatus::Failed {
        return Err("Check failed".into());
    }
    if !fresh.eligible() || !fresh.item.can_apply || fresh.item.status != UpdateStatus::Available {
        return Ok(Outcome::Skipped);
    }
    apply_ready(host, &fresh, true).await
}

pub(super) async fn retry_runtime<H: Host>(
    host: &H,
    key: &str,
    report: &mut Report,
) -> Result<Value, HostError> {
    let entries = managed::list(host, true, None).await;
    let entry = entries
        .iter()
        .find(|e| e.key() == key && e.retryable_runtime())
        .ok_or_else(|| HostError::new("stale", "Check for updates again."))?;
    let result = apply_ready(host, entry, false).await;
    record(host, report, entry, result.clone());
    result
        .map(|_| Value::Null)
        .map_err(|message| HostError::new("update_failed", message))
}

pub(super) async fn apply_component<H: Host>(
    host: &H,
    key: &str,
    report: &mut Report,
) -> Result<Value, HostError> {
    let entries = managed::list(host, true, None).await;
    let entry = entries
        .iter()
        .find(|e| e.key() == key && e.actionable())
        .ok_or_else(|| HostError::new("stale", "Check for updates again."))?;
    let result = apply_ready(host, entry, false).await;
    record(host, report, entry, result.clone());
    result
        .map(|_| Value::Null)
        .map_err(|message| HostError::new("update_failed", message))
}

async fn apply_ready<H: Host>(
    host: &H,
    entry: &Entry,
    background: bool,
) -> Result<Outcome, String> {
    progress(
        host,
        format!("Updating {}…", entry.item.label),
        BTreeSet::from([entry.key()]),
    )
    .await;
    let result = managed::request(host, entry, "apply", background).await?;
    if result == Outcome::Applied {
        state::change(host, |st| {
            st.record(
                entry.item.label.clone(),
                entry.item.latest_version.clone().unwrap_or_default(),
                true,
            )
        })
        .await
        .map_err(|e| e.message)?;
    }
    Ok(result)
}
