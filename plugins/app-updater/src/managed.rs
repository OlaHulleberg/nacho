use nacho_contracts::managed_updates::{
    ListManagedUpdatesReq, ListManagedUpdatesRes, ManagedUpdate, ManagedUpdateOutcome,
    ManagedUpdateReq, ManagedUpdateRes, UpdateStatus,
};
use nacho_contracts::services;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::host::{Host, call_json};

pub(crate) struct Entry {
    pub service: String,
    pub item: ManagedUpdate,
}

async fn providers<H: Host>(host: &H) -> Vec<String> {
    let Ok(status) = host
        .call(services::KERNEL_CONTROL, "status", Value::Null)
        .await
    else {
        return Vec::new();
    };
    status["active_services"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| s.starts_with(services::UPDATE_PROVIDER_PREFIX))
        .map(str::to_owned)
        .collect()
}

pub(crate) async fn list<H: Host>(host: &H, sidebar_only: bool) -> Vec<Entry> {
    let mut entries = Vec::new();
    let request = ListManagedUpdatesReq {
        sidebar_only,
        cached_only: true,
    };
    for service in providers(host).await {
        if let Ok(items) =
            call_json::<_, _, ListManagedUpdatesRes>(host, &service, "list", &request).await
        {
            entries.extend(items.into_iter().map(|item| Entry {
                service: service.clone(),
                item,
            }));
        }
    }
    entries.sort_by(|a, b| {
        a.item
            .category
            .cmp(&b.item.category)
            .then(a.item.label.cmp(&b.item.label))
    });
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
    if id.is_empty() || !providers(host).await.iter().any(|p| p == service) {
        return crate::api::failed("This update provider is no longer active.".into());
    }
    let request = ManagedUpdateReq {
        id: id.into(),
        background: false,
    };
    match call_json::<_, _, ManagedUpdateRes>(host, service, method, &request).await {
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
    }
}
