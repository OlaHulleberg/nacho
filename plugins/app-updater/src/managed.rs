use nacho_contracts::managed_updates::{
    ListManagedUpdatesReq, ListManagedUpdatesRes, ManagedUpdate, ManagedUpdateItemRes,
    ManagedUpdateOutcome, ManagedUpdateReq, ManagedUpdateRes, UpdateStatus,
};
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, encode};

#[derive(serde::Serialize, serde::Deserialize)]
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
    let services = providers(host, owner).await;
    if services.is_empty() {
        return Vec::new();
    }
    let request = ListManagedUpdatesReq {
        sidebar_only: false,
        cached_only,
    };
    let mut entries = fetch_lists(host, &services, &request).await;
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

async fn fetch_lists<H: Host>(
    host: &H,
    services: &[String],
    request: &ListManagedUpdatesReq,
) -> Vec<Entry> {
    if services.len() > 1
        && let Ok(input) = encode(request)
    {
        let calls: Vec<_> = services
            .iter()
            .map(|service| ParallelCall {
                service: service.clone(),
                method: "list".into(),
                input: input.clone(),
            })
            .collect();
        if let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
            host,
            services::KERNEL_CONTROL,
            "call_parallel",
            &calls,
        )
        .await
        {
            return decode_list_results(services, results);
        }
    }
    let mut entries = Vec::new();
    for service in services {
        if let Ok(items) =
            call_json::<_, _, ListManagedUpdatesRes>(host, service, "list", request).await
        {
            entries.extend(items.into_iter().map(|item| Entry {
                service: service.clone(),
                item,
            }));
        }
    }
    entries
}

fn decode_list_results(services: &[String], results: Vec<Result<Value, String>>) -> Vec<Entry> {
    let mut entries = Vec::new();
    for (service, result) in services.iter().zip(results) {
        if let Ok(value) = result
            && let Ok(items) = serde_json::from_value::<ListManagedUpdatesRes>(value)
        {
            entries.extend(items.into_iter().map(|item| Entry {
                service: service.clone(),
                item,
            }));
        }
    }
    entries
}

impl Entry {
    pub fn key(&self) -> String {
        format!("component:{}:{}", self.service, self.item.id)
    }
    pub fn eligible(&self) -> bool {
        self.item.auto_update && self.checkable()
    }
    pub fn retryable_runtime(&self) -> bool {
        self.item.category == "Runtime"
            && self.item.status == UpdateStatus::Failed
            && self.item.can_apply
            && self.item.remote_auto_update.is_none()
    }
    pub fn actionable(&self) -> bool {
        self.item.can_apply
            && matches!(self.item.status, UpdateStatus::Available | UpdateStatus::Failed)
    }
    fn checkable(&self) -> bool {
        !matches!(
            self.item.status,
            UpdateStatus::Pinned | UpdateStatus::Unavailable | UpdateStatus::Updating
        )
    }
}

pub(crate) fn check_groups(entries: &[Entry]) -> Vec<(String, Vec<&Entry>)> {
    let mut groups: Vec<(String, Vec<&Entry>)> = Vec::new();
    for entry in entries.iter().filter(|entry| {
        entry.checkable()
            || (entry.item.category == "Runtime" && entry.item.status == UpdateStatus::Updating)
    }) {
        if let Some((_, items)) = groups.iter_mut().find(|(svc, _)| svc == &entry.service) {
            items.push(entry);
        } else {
            groups.push((entry.service.clone(), vec![entry]));
        }
    }
    groups
}

pub(crate) fn batch_check_call(service: &str, items: &[&Entry]) -> Result<ParallelCall, HostError> {
    let request = ManagedUpdateReq {
        id: "*".to_owned(),
        background: false,
        ids: items.iter().map(|entry| entry.item.id.clone()).collect(),
    };
    Ok(ParallelCall {
        service: service.to_owned(),
        method: "check".into(),
        input: encode(&request)?,
    })
}

pub(crate) fn apply_batch_results<'a, H: Host>(
    host: &H,
    groups: &[(String, Vec<&'a Entry>)],
    results: &[Result<Value, String>],
) -> Vec<&'a Entry> {
    let mut fallback = Vec::new();
    let mut view = host.live().view();
    for (idx, (_, items)) in groups.iter().enumerate() {
        match results.get(idx) {
            Some(Ok(value)) => apply_group_value(&mut view.failed, items, value),
            Some(Err(err)) if is_unsupported_wildcard(err) => fallback.extend(items.iter().copied()),
            Some(Err(_)) | None => mark_all(&mut view.failed, items, false),
        }
    }
    fallback
}

pub(crate) async fn run_fallback_checks<H: Host>(host: &H, items: &[&Entry]) {
    if items.is_empty() {
        return;
    }
    let calls: Vec<_> = items
        .iter()
        .map(|entry| ParallelCall {
            service: entry.service.clone(),
            method: "check".into(),
            input: json!({"id":entry.item.id,"background":false}),
        })
        .collect();
    let Ok(results) = call_json::<_, _, Vec<Result<Value, String>>>(
        host,
        services::KERNEL_CONTROL,
        "call_parallel",
        &calls,
    )
    .await
    else {
        let mut view = host.live().view();
        mark_all(&mut view.failed, items, false);
        return;
    };
    let mut view = host.live().view();
    let mut results = results.into_iter();
    for entry in items {
        let result = results
            .next()
            .and_then(Result::ok)
            .and_then(|value| serde_json::from_value(value).ok());
        set_failed(&mut view.failed, entry, result.is_some_and(|res| outcome(res).is_ok()));
    }
}

fn apply_group_value(
    failed: &mut std::collections::BTreeSet<String>,
    items: &[&Entry],
    value: &Value,
) {
    let Ok(res) = serde_json::from_value::<ManagedUpdateRes>(value.clone()) else {
        mark_all(failed, items, false);
        return;
    };
    if res.items.is_empty() {
        mark_all(failed, items, outcome(res).is_ok());
        return;
    }
    for entry in items {
        let ok = res
            .items
            .iter()
            .find(|item| item.id == entry.item.id)
            .is_some_and(item_succeeded);
        set_failed(failed, entry, ok);
    }
}

fn item_succeeded(item: &ManagedUpdateItemRes) -> bool {
    item.outcome != ManagedUpdateOutcome::Failed
        && (item.ok || item.outcome != ManagedUpdateOutcome::Applied)
}

fn mark_all(failed: &mut std::collections::BTreeSet<String>, items: &[&Entry], ok: bool) {
    for entry in items {
        set_failed(failed, entry, ok);
    }
}

fn set_failed(failed: &mut std::collections::BTreeSet<String>, entry: &Entry, ok: bool) {
    if ok {
        failed.remove(&entry.key());
    } else {
        failed.insert(entry.key());
    }
}

fn is_unsupported_wildcard(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    [
        "unknown_item",
        "missing_harness",
        "unknown_method",
        "invalid_input",
        "unknown",
    ]
    .iter()
    .any(|token| lower.contains(token))
}

pub(crate) async fn request<H: Host>(
    host: &H,
    entry: &Entry,
    method: &str,
    background: bool,
) -> Result<ManagedUpdateOutcome, String> {
    let req = ManagedUpdateReq {
        id: entry.item.id.clone(),
        background,
        ids: Vec::new(),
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
