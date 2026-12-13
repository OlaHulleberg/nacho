use std::collections::BTreeSet;

use nacho_contracts::managed_updates::{
    ListManagedUpdatesReq, ManagedUpdate, ManagedUpdateNotice, ManagedUpdateOutcome,
    ManagedUpdateReq, ManagedUpdateRes, UpdateStatus,
};
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use super::KernelStatusSlim;
use crate::host::{Host, HostError, call_json};
use crate::store;

#[derive(Default)]
struct Report {
    updated: Vec<String>,
    deferred: Vec<String>,
    failed: Vec<String>,
}

impl Report {
    fn summary(&self, count: usize) -> String {
        let mut parts = vec![format!(
            "Updated {count} plugin{}",
            if count == 1 { "" } else { "s" }
        )];
        if !self.updated.is_empty() {
            parts.push(format!("Updated {}", self.updated.join(", ")));
        }
        if !self.deferred.is_empty() {
            parts.push(format!("Deferred while busy: {}", self.deferred.join(", ")));
        }
        if !self.failed.is_empty() {
            parts.push(format!(
                "Failed: {}. Retry in Settings → Updates.",
                self.failed.join(" · ")
            ));
        }
        parts.join(" · ")
    }
}

fn providers(status: KernelStatusSlim, owner: Option<&str>) -> BTreeSet<String> {
    let owned: BTreeSet<_> = status
        .plugins
        .into_iter()
        .filter(|p| owner.is_none_or(|id| p.id == id))
        .filter(|p| p.state == "Active" || (p.state.is_null() && status.active_services.is_some()))
        .flat_map(|p| p.provides)
        .collect();
    status
        .active_services
        .as_ref()
        .unwrap_or(&owned)
        .iter()
        .filter(|service| service.starts_with(services::UPDATE_PROVIDER_PREFIX))
        .filter(|service| owner.is_none() || owned.contains(*service))
        .cloned()
        .collect()
}

async fn notify<H: Host>(host: &H, notice: Option<&ManagedUpdateNotice>) {
    store::save_notice(host, notice).await;
    let event = json!({"kind":"plugin_repos","notice":notice});
    let _ = host.emit(topics::UPDATES_CHANGED, event.clone()).await;
    let _ = host.emit(topics::UI_UPDATED, event).await;
}

pub(super) async fn dismiss<H: Host>(host: &H) -> Result<Value, HostError> {
    if store::notice(host).await.is_some_and(|n| !n.running) {
        notify(host, None).await;
    }
    Ok(Value::Null)
}

async fn progress<H: Host>(host: &H, message: String) {
    notify(
        host,
        Some(&ManagedUpdateNotice {
            message,
            running: true,
            warning: false,
        }),
    )
    .await;
}

pub(super) async fn reconcile<H: Host>(host: &H, owner: Option<&str>, count: usize) -> String {
    let mut report = Report::default();
    let status = call_json(host, services::KERNEL_CONTROL, "status", &Value::Null).await;
    match status {
        Ok(status) => {
            let services = providers(status, owner);
            if services.is_empty() {
                return report.summary(count);
            }
            progress(host, "Checking managed components…".into()).await;
            run(host, &services, &mut report).await;
        }
        Err(error) => report
            .failed
            .push(format!("Update discovery: {}", error.message)),
    }
    let message = report.summary(count);
    let notice = ManagedUpdateNotice {
        message: message.clone(),
        running: false,
        warning: !report.failed.is_empty(),
    };
    notify(host, Some(&notice)).await;
    message
}

fn eligible(item: &ManagedUpdate) -> bool {
    item.auto_update
        && !matches!(
            item.status,
            UpdateStatus::Pinned | UpdateStatus::Unavailable | UpdateStatus::Updating
        )
}

async fn list<H: Host>(host: &H, service: &str) -> Result<Vec<ManagedUpdate>, HostError> {
    call_json(host, service, "list", &ListManagedUpdatesReq::default()).await
}

#[derive(Default)]
struct Discovery<'a> {
    runtimes: Vec<(&'a str, ManagedUpdate)>,
    others: Vec<(&'a str, ManagedUpdate)>,
    errors: Vec<String>,
}

async fn discover<'a, H: Host>(host: &H, services: &'a BTreeSet<String>) -> Discovery<'a> {
    let mut found = Discovery::default();
    for service in services {
        let items = match list(host, service).await {
            Ok(items) => items,
            Err(error) => {
                found.errors.push(format!("{service}: {}", error.message));
                continue;
            }
        };
        for item in items.into_iter().filter(eligible) {
            if item.category == "Runtime" {
                found.runtimes.push((service, item));
            } else {
                found.others.push((service, item));
            }
        }
    }
    found
}

async fn run<H: Host>(host: &H, services: &BTreeSet<String>, report: &mut Report) {
    let mut found = discover(host, services).await;
    for (service, item) in found.runtimes {
        process(host, service, item, report).await;
    }
    if !report.updated.is_empty() {
        found = discover(host, services).await;
    }
    report.failed.extend(found.errors);
    for (service, item) in found.others {
        process(host, service, item, report).await;
    }
}

async fn process<H: Host>(host: &H, service: &str, item: ManagedUpdate, report: &mut Report) {
    match check_and_apply(host, service, &item).await {
        Ok(ManagedUpdateOutcome::Applied) => report.updated.push(item.label),
        Ok(ManagedUpdateOutcome::DeferredBusy) => report.deferred.push(item.label),
        Ok(_) => {}
        Err(error) => report
            .failed
            .push(format!("{}: {}", item.label, error.message)),
    }
}

async fn check_and_apply<H: Host>(
    host: &H,
    service: &str,
    item: &ManagedUpdate,
) -> Result<ManagedUpdateOutcome, HostError> {
    progress(host, format!("Checking {}…", item.label)).await;
    let checked = action(host, service, "check", item).await?;
    if checked != ManagedUpdateOutcome::Applied {
        return Ok(checked);
    }
    let Some(fresh) = list(host, service)
        .await?
        .into_iter()
        .find(|i| i.id == item.id && i.target == item.target)
    else {
        return Ok(ManagedUpdateOutcome::Skipped);
    };
    if fresh.status == UpdateStatus::Failed {
        return Err(HostError::new(
            "check_failed",
            fresh.message.unwrap_or_else(|| "Check failed".into()),
        ));
    }
    if !eligible(&fresh) || fresh.status != UpdateStatus::Available || !fresh.can_apply {
        return Ok(ManagedUpdateOutcome::Skipped);
    }
    progress(host, format!("Updating {}…", fresh.label)).await;
    action(host, service, "apply", &fresh).await
}

async fn action<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    item: &ManagedUpdate,
) -> Result<ManagedUpdateOutcome, HostError> {
    let request = ManagedUpdateReq {
        id: item.id.clone(),
        background: false,
    };
    let result: ManagedUpdateRes = call_json(host, service, method, &request).await?;
    if result.outcome == ManagedUpdateOutcome::Failed
        || (!result.ok && result.outcome == ManagedUpdateOutcome::Applied)
    {
        return Err(HostError::new(
            "managed_update",
            result.message.unwrap_or_else(|| format!("{method} failed")),
        ));
    }
    Ok(result.outcome)
}
