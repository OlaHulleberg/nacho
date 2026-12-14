use super::*;
use nacho_contracts::storage::KvListRes;

const SINGLE: [(&str, &str, &str); 6] = [
    ("github:config", "github", "config"),
    ("thread_titles:settings", "thread_titles", "settings"),
    ("ui_prefs:pinned_models", "ui_state", "pinned_models"),
    ("plugins:plugin_repos.sources", "plugin_repos", "sources"),
    (
        "plugins:plugin_repos.installed",
        "plugin_repos",
        "installed",
    ),
    (
        "plugins:kernel.disabled_plugins",
        "kernel",
        "disabled_plugins",
    ),
];

const UI: &[&str] = &[
    "theme_mode",
    "use_system_titlebar",
    "preferences",
    "artwork",
];

pub(super) async fn list(host: &impl Host, namespace: &str) -> Result<Rows, HostError> {
    let entries: KvListRes = call_json(
        host,
        services::STORAGE,
        "kv_list",
        &json!({"namespace":namespace,"prefix":""}),
    )
    .await?;
    Ok(entries
        .entries
        .into_iter()
        .map(|e| (e.key, e.value))
        .collect())
}

pub(super) async fn write(
    host: &impl Host,
    ns: &str,
    key: &str,
    value: &Value,
) -> Result<(), HostError> {
    if value.is_null() {
        host.call(
            services::STORAGE,
            "kv_delete",
            json!({"namespace":ns,"key":key}),
        )
        .await?;
        Ok(())
    } else {
        store::put(host, ns, key, value).await
    }
}

pub(super) fn select(value: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .filter_map(|&key| Some((key.into(), value.get(key)?.clone())))
            .collect(),
    )
}

fn provider(key: &str, v: &Value) -> Option<Value> {
    if key == "active" {
        Some(select(
            v,
            &[
                "provider_id",
                "account_id",
                "model",
                "reasoning_effort",
                "permission_mode",
            ],
        ))
    } else if key.starts_with("cfg:") || key.starts_with("acct:") {
        Some(select(
            v,
            &["api_key", "base_url", "custom_model", "connected"],
        ))
    } else {
        None
    }
}

fn preferences(v: &Value) -> Value {
    let mut settings = v.clone();
    if let Some(map) = settings.as_object_mut() {
        map.retain(|k, _| {
            !matches!(
                k.as_str(),
                "selected_session_id"
                    | "active_view"
                    | "status_banner"
                    | "selected_file"
                    | "focus"
                    | "sidebar_open"
                    | "drawer"
                    | "drawers"
                    | "search_query"
                    | "search"
                    | "settings_tab"
                    | "selected_provider_id"
            )
        });
    }
    settings
}

fn portable(id: &str, v: &Value) -> Value {
    match id {
        "ui_prefs:preferences" => preferences(v),
        "github:config" => select(
            v,
            &[
                "token",
                "auth_mode",
                "account",
                "app_id",
                "installation_id",
                "api_base",
            ],
        ),
        "thread_titles:settings" => {
            select(v, &["mode", "instructions", "selection", "custom_prompt"])
        }
        "plugins:plugin_repos.installed" => plugins::references(v),
        "plugins:plugin_repos.sources" => plugins::sources(v),
        _ => v.clone(),
    }
}

pub(super) async fn snapshot(host: &impl Host, state: &Baseline) -> Result<Rows, HostError> {
    let mut rows = Rows::new();
    for (key, v) in list(host, "providers").await? {
        if let Some(value) = provider(&key, &v) {
            rows.insert(format!("providers:{key}"), value);
        }
    }
    for (id, ns, key) in SINGLE {
        if let Some(v) = store::get::<Value, _>(host, ns, key).await? {
            rows.insert(id.into(), portable(id, &v));
        }
    }
    plugins::overlay_pending(&mut rows, state);
    let studio = store::get::<Value, _>(host, "ui_state", "studio")
        .await?
        .unwrap_or_default();
    for &key in UI {
        if let Some(value) = studio.get(key) {
            let id = format!("ui_prefs:{key}");
            rows.insert(id.clone(), portable(&id, value));
        }
    }
    projects::snapshot(host, state, &mut rows).await?;
    Ok(rows)
}

async fn preference(host: &impl Host, key: &str, value: Value) -> Result<(), HostError> {
    let mut studio = store::get::<Value, _>(host, "ui_state", "studio")
        .await?
        .unwrap_or(json!({}));
    let obj = studio.as_object_mut().ok_or_else(invalid)?;
    if value.is_null() {
        obj.remove(key);
    } else {
        obj.insert(key.into(), value);
    }
    store::put(host, "ui_state", "studio", &studio).await
}

pub(super) async fn apply(
    host: &impl Host,
    state: &mut Baseline,
    id: &str,
    v: Value,
) -> Result<(), HostError> {
    if let Some((_, ns, key)) = SINGLE.iter().find(|(name, _, _)| *name == id) {
        let value = if v.is_null() { v } else { portable(id, &v) };
        if id.starts_with("plugins:") {
            return plugins::apply(host, state, key, value).await;
        }
        return write(host, ns, key, &value).await;
    }
    match id.split_once(':') {
        Some(("ui_prefs", key)) if UI.contains(&key) => {
            preference(host, key, portable(id, &v)).await
        }
        Some(("providers", key)) => {
            if let Some(filtered) = provider(key, &v) {
                write(
                    host,
                    "providers",
                    key,
                    if v.is_null() { &v } else { &filtered },
                )
                .await?;
            }
            Ok(())
        }
        Some(("projects", key)) => projects::apply(host, state, key, v).await,
        _ => Ok(()),
    }
}
