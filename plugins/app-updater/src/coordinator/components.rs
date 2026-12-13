use super::*;
use crate::managed::{self, Entry};
use nacho_contracts::managed_updates::{ManagedUpdateOutcome as Outcome, UpdateStatus};

pub(super) async fn reconcile<H: Host>(host: &H, pass: &mut Pass) -> Result<(), HostError> {
    let owner = match &pass.mode {
        Mode::Components(_, owner) => owner.clone(),
        _ => None,
    };
    let launch = if pass.mode == Mode::Startup {
        host.live()
            .launch_inventory
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    } else {
        None
    };
    let mut entries = if let Some(items) = launch.filter(|items| !items.is_empty()) {
        items
    } else {
        managed::list(host, false, owner.as_deref()).await
    };
    if entries.is_empty() {
        return Ok(());
    }
    progress(host, "Checking managed components…".into(), BTreeSet::new()).await;
    if pass.mode == Mode::Check {
        check_manually(host, &entries).await;
        return Ok(());
    }
    for entry in entries.iter().filter(|e| e.item.category == "Runtime") {
        process(host, pass, entry).await?;
    }
    if !pass.report.updated.is_empty() {
        entries = managed::list(host, false, owner.as_deref()).await;
    }
    for entry in entries.iter().filter(|e| e.item.category != "Runtime") {
        process(host, pass, entry).await?;
    }
    Ok(())
}

async fn check_manually<H: Host>(host: &H, entries: &[Entry]) {
    if let Err(error) = managed::check_all(host, entries).await {
        let message = if error.code == "unknown_method" {
            "Update the desktop app to check managed components together."
        } else {
            "Could not check managed components. Try again."
        };
        notify(host, message, false).await;
    }
}

async fn process<H: Host>(host: &H, pass: &mut Pass, entry: &Entry) -> Result<(), HostError> {
    let key = entry.key();
    if !pass.selects(&key) || !entry.eligible() || !state::load(host).await?.allows(&key) {
        return Ok(());
    }
    let label = entry.item.label.clone();
    let result = check_and_apply(host, entry).await;
    let mut view = host.live().view();
    view.active.clear();
    view.failed.remove(&key);
    view.deferred.remove(&key);
    match result {
        Ok(Outcome::Applied) => pass.report.updated.push(label),
        Ok(Outcome::DeferredBusy) => {
            view.deferred.insert(key);
            pass.report.deferred.push(label);
        }
        Err(error) => {
            view.failed.insert(key);
            pass.report.failed.push(format!("{label}: {error}"));
        }
        _ => {}
    }
    Ok(())
}

async fn check_and_apply<H: Host>(host: &H, entry: &Entry) -> Result<Outcome, String> {
    progress(
        host,
        format!("Checking {}…", entry.item.label),
        BTreeSet::new(),
    )
    .await;
    let checked = managed::request(host, entry, "check").await?;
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
    progress(
        host,
        format!("Updating {}…", fresh.item.label),
        BTreeSet::from([fresh.key()]),
    )
    .await;
    if !state::load(host)
        .await
        .map_err(|e| e.message)?
        .allows(&fresh.key())
    {
        return Ok(Outcome::Skipped);
    }
    let result = managed::request(host, &fresh, "apply").await?;
    if result == Outcome::Applied {
        state::change(host, |st| {
            st.record(
                fresh.item.label,
                fresh.item.latest_version.unwrap_or_default(),
                true,
            )
        })
        .await
        .map_err(|e| e.message)?;
    }
    Ok(result)
}
