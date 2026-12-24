use crate::{
    contributors::Contributors,
    host::{Host, HostError, decode, encode},
    manifest::ID,
};
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Page {
    Existing,
    New,
    Error,
    Restore,
    Cloud,
    Compute,
    Agents,
    Finish,
    #[default]
    #[serde(other)]
    Welcome,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct State {
    pub page: Page,
    pub entry: Option<String>,
    pub account: Value,
    #[serde(skip)]
    pub progress: Option<String>,
    pub error: Option<String>,
    pub use_cli: bool,
}

impl State {
    pub fn current(&self, plugins: &Contributors) -> Page {
        match self.page {
            Page::Compute if plugins.compute.is_none() => self.after_compute(plugins),
            Page::Agents if plugins.agents.is_none() => Page::Finish,
            page => page,
        }
    }

    pub fn after_compute(&self, plugins: &Contributors) -> Page {
        if plugins.agents.is_some()
            && !self.account["summary"]["signed_in_harnesses"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        {
            Page::Agents
        } else {
            Page::Finish
        }
    }

    pub async fn load(host: &impl Host) -> Option<(Self, Contributors)> {
        if get(host, "done").await.ok()? == true {
            return None;
        }
        let saved = get(host, "flow").await.ok()?;
        let mut state: Self = if saved.is_null() {
            Self::default()
        } else {
            decode(saved).ok()?
        };
        let plugins = Contributors::load(host).await?;
        if let Some(id) = &state.entry {
            if id != &plugins.entry.plugin_id {
                return None;
            }
        } else if !unconfigured(host).await.ok()? {
            return None;
        }
        state.progress = get(host, "progress")
            .await
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned));
        Some((state, plugins))
    }

    pub async fn save(&self, host: &impl Host) -> Result<(), HostError> {
        put(host, "flow", encode(self)?).await?;
        if let Some(progress) = &self.progress {
            let request = json!({
                "namespace":"ui_onboarding", "key":"progress", "value":progress,
                "ephemeral":true, "lease":{"on_drop":topics::UI_SLOT_UPDATED,"event":slot_update()}
            });
            host.call(services::STORAGE, "kv_put", request).await?;
        }
        notify(host).await
    }
}

pub(crate) async fn clear_progress(host: &impl Host) -> Result<(), HostError> {
    host.call(
        services::STORAGE,
        "kv_delete",
        json!({
            "namespace":"ui_onboarding", "key":"progress", "ephemeral":true
        }),
    )
    .await?;
    Ok(())
}

async fn unconfigured(host: &impl Host) -> Result<bool, HostError> {
    let sessions = host
        .call(services::SESSION, "list_sessions", Value::Null)
        .await?;
    if !sessions["sessions"].as_array().is_some_and(Vec::is_empty) {
        return Ok(false);
    }
    let providers = host
        .call(services::PROVIDERS, "get_state", Value::Null)
        .await?;
    let runtimes = host.call(services::RUNTIMES, "list", Value::Null).await?;
    Ok(providers["ready"] != true
        && providers["providers"].as_array().is_some_and(|rows| {
            rows.iter().all(|p| {
                p["key_source"] != "stored"
                    && p["base_url_override"].is_null()
                    && p["masked_key"].is_null()
            })
        })
        && runtimes["runtimes"].as_array().is_some_and(|rows| {
            rows.iter().all(|r| {
                r["id"] == "local" || (r["readiness"] == "needs_auth" && r["inventory"].is_null())
            })
        }))
}

async fn get(host: &impl Host, key: &str) -> Result<Value, HostError> {
    let res = host
        .call(
            services::STORAGE,
            "kv_get",
            json!({"namespace":"ui_onboarding","key":key}),
        )
        .await?;
    Ok(res["value"].clone())
}

async fn put(host: &impl Host, key: &str, value: Value) -> Result<(), HostError> {
    host.call(
        services::STORAGE,
        "kv_put",
        json!({"namespace":"ui_onboarding","key":key,"value":value}),
    )
    .await?;
    Ok(())
}

fn slot_update() -> Value {
    json!({"plugin_id":ID,"slot_id":"startup"})
}

async fn notify(host: &impl Host) -> Result<(), HostError> {
    host.emit(topics::UI_SLOT_UPDATED, slot_update()).await
}

pub(crate) async fn select(host: &impl Host, runtime: &str) -> Result<(), HostError> {
    host.call(
        services::RUNTIMES,
        "set_default",
        json!({"runtime_id":runtime}),
    )
    .await?;
    Ok(())
}

pub(crate) async fn finish(host: &impl Host, runtime: &str) -> Result<(), HostError> {
    select(host, runtime).await?;
    put(host, "done", json!(true)).await?;
    let _ = put(host, "flow", Value::Null).await;
    let _ = host
        .call(
            "service.ui.sidebar",
            "ui_action",
            json!({"surface_id":"startup","plugin_id":"nacho.ui.sidebar",
        "service":"service.ui.sidebar","action_id":"new_thread","payload":{}}),
        )
        .await;
    notify(host).await
}
