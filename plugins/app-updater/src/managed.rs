use nacho_contracts::managed_updates::{
    ListManagedUpdatesReq, ListManagedUpdatesRes, ManagedUpdate, ManagedUpdateOutcome,
    ManagedUpdateReq, ManagedUpdateRes, UpdateStatus,
};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json};

pub(crate) struct Entry {
    pub service: String,
    pub item: ManagedUpdate,
}

async fn providers<H: Host>(host: &H, owner: Option<&str>) -> Vec<String> {
    let Ok(status) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return Vec::new();
    };
    let owned = status["plugins"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|p| owner.is_some_and(|id| p["id"] == id) && p["state"] == "Active")
        .and_then(|p| p["provides"].as_array());
    status["active_services"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| s.starts_with(services::UPDATE_PROVIDER_PREFIX))
        .filter(|s| {
            owner.is_none() || owned.is_some_and(|services| services.iter().any(|id| id == *s))
        })
        .map(str::to_owned)
        .collect()
}

pub(crate) async fn list<H: Host>(host: &H, cached_only: bool, owner: Option<&str>) -> Vec<Entry> {
    let mut entries = Vec::new();
    let request = ListManagedUpdatesReq {
        sidebar_only: false,
        cached_only,
    };
    for service in providers(host, owner).await {
        if let Ok(items) =
            call_json::<_, _, ListManagedUpdatesRes>(host, &service, "list", &request).await
        {
            entries.extend(items.into_iter().map(|item| Entry {
                service: service.clone(),
                item,
            }));
        }
    }
    if cached_only {
        entries.sort_by(|a, b| {
            a.item
                .category
                .cmp(&b.item.category)
                .then(a.item.label.cmp(&b.item.label))
        });
    }
    entries
}

pub(crate) async fn setup_tab<H: Host>(host: &H, entries: &[Entry]) -> Option<String> {
    if !entries
        .iter()
        .any(|entry| entry.item.status == UpdateStatus::Unavailable)
    {
        return None;
    }
    let extensions = host
        .call(
            crate::manifest::UI_SHELL_SERVICE,
            "list_extensions",
            Value::Null,
        )
        .await
        .ok()?;
    let sections = extensions["settings_sections"].as_array()?;
    ["hosts", "agents", "acp-agents", "compute"]
        .into_iter()
        .find_map(|tab| {
            sections.iter().find(|section| {
                section["id"] == tab
                    || section["replaces"]
                        .as_array()
                        .is_some_and(|ids| ids.iter().any(|id| id == tab))
            })?["id"]
                .as_str()
                .map(str::to_owned)
        })
}

pub(crate) async fn action<H: Host>(host: &H, method: &str, payload: &Value) -> UiActionRes {
    let service = payload["provider"].as_str().unwrap_or_default();
    let id = payload["id"].as_str().unwrap_or_default();
    if id.is_empty() || !providers(host, None).await.iter().any(|p| p == service) {
        return crate::api::failed("This update provider is no longer active.".into());
    }
    let Ok(guard) = host.live().start() else {
        return crate::api::failed("Another update is in progress.".into());
    };
    let key = format!("component:{service}:{id}");
    let entry = list(host, true, None)
        .await
        .into_iter()
        .find(|e| e.key() == key);
    let label = entry.as_ref().map_or(id, |e| &e.item.label);
    if method == "apply" {
        let mut view = host.live().view();
        view.progress = Some(format!("Updating {label}…"));
        view.active.insert(key.clone());
    }
    crate::api::emit_updated(host).await;
    let request = ManagedUpdateReq {
        id: id.into(),
        background: false,
    };
    let response = match call_json::<_, _, ManagedUpdateRes>(host, service, method, &request).await
    {
        Ok(result) => {
            let outcome = if !result.ok && result.outcome == ManagedUpdateOutcome::Applied {
                ManagedUpdateOutcome::Failed
            } else {
                result.outcome
            };
            UiActionRes {
                ok: result.ok && outcome != ManagedUpdateOutcome::Failed,
                message: result.message,
                data: json!({"outcome": outcome}),
            }
        }
        Err(error) => crate::api::failed(error.message),
    };
    host.live().view().clear(&key);
    if !response.ok {
        host.live().view().failed.insert(key);
    } else if method == "apply" && response.data["outcome"] == "applied" {
        let version = entry
            .as_ref()
            .and_then(|e| e.item.latest_version.clone())
            .unwrap_or_default();
        let _ = crate::state::change(host, |st| st.record(label.into(), version, false)).await;
    }
    drop(guard);
    crate::api::emit_updated(host).await;
    response
}

impl Entry {
    pub fn key(&self) -> String {
        format!("component:{}:{}", self.service, self.item.id)
    }
    pub fn eligible(&self) -> bool {
        self.item.auto_update && self.checkable()
    }
    fn checkable(&self) -> bool {
        !matches!(
            self.item.status,
            UpdateStatus::Pinned | UpdateStatus::Unavailable | UpdateStatus::Updating
        )
    }
}

pub(crate) async fn check_all<H: Host>(host: &H, entries: &[Entry]) -> Result<(), HostError> {
    let items: Vec<_> = entries.iter().filter(|entry| entry.checkable()).collect();
    if items.is_empty() {
        return Ok(());
    }
    let calls: Vec<_> = items
        .iter()
        .map(|entry| ParallelCall {
            service: entry.service.clone(),
            method: "check".into(),
            input: json!({"id":entry.item.id,"background":false}),
        })
        .collect();
    let results: Vec<Result<Value, String>> =
        call_json(host, services::KERNEL_CONTROL, "call_parallel", &calls).await?;
    let mut view = host.live().view();
    let mut results = results.into_iter();
    for entry in items {
        let result = results
            .next()
            .and_then(Result::ok)
            .and_then(|value| serde_json::from_value(value).ok());
        if result.is_some_and(|res| outcome(res).is_ok()) {
            view.failed.remove(&entry.key());
        } else {
            view.failed.insert(entry.key());
        }
    }
    Ok(())
}

pub(crate) async fn request<H: Host>(
    host: &H,
    entry: &Entry,
    method: &str,
) -> Result<ManagedUpdateOutcome, String> {
    let req = ManagedUpdateReq {
        id: entry.item.id.clone(),
        background: true,
    };
    let result: ManagedUpdateRes = call_json(host, &entry.service, method, &req)
        .await
        .map_err(|e| e.message)?;
    outcome(result)
}

fn outcome(result: ManagedUpdateRes) -> Result<ManagedUpdateOutcome, String> {
    if result.outcome == ManagedUpdateOutcome::Failed
        || (!result.ok && result.outcome == ManagedUpdateOutcome::Applied)
    {
        return Err(result.message.unwrap_or_else(|| "Update failed".into()));
    }
    Ok(result.outcome)
}

pub(crate) async fn fresh<H: Host>(host: &H, entry: &Entry) -> Result<Option<Entry>, String> {
    let items: ListManagedUpdatesRes = call_json(
        host,
        &entry.service,
        "list",
        &ListManagedUpdatesReq::default(),
    )
    .await
    .map_err(|e| e.message)?;
    Ok(items
        .into_iter()
        .find(|item| item.id == entry.item.id && item.target == entry.item.target)
        .map(|item| Entry {
            service: entry.service.clone(),
            item,
        }))
}
