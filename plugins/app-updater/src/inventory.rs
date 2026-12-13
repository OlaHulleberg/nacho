use crate::{
    host::{Host, HostError, decode},
    state,
};
use nacho_contracts::services;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Catalog {
    pub catalog: Vec<Plugin>,
    pub updating_plugins: Vec<String>,
    pub syncing: Vec<String>,
    pub sources: Vec<Source>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Source {
    pub id: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Plugin {
    pub id: String,
    pub name: String,
    pub status: String,
    pub version: String,
    pub installed_version: Option<String>,
    pub repo_id: String,
}
impl Plugin {
    pub fn key(&self) -> String {
        format!("plugin:{}", self.id)
    }
    pub fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.id
        } else {
            &self.name
        }
    }
}
pub(crate) async fn catalog<H: Host>(host: &H, refresh: bool) -> Result<Catalog, HostError> {
    let method = if refresh {
        "refresh_inventory"
    } else {
        "update_inventory"
    };
    let mut data: Catalog = decode(host.call(services::PLUGIN_REPOS, method, json!({})).await?)?;
    data.catalog.retain(|i| i.installed_version.is_some());
    data.catalog
        .sort_by_key(|i| (i.status != "update_available", i.label().to_lowercase()));
    Ok(data)
}

pub(crate) async fn manual<H: Host>(host: &H, event: &Value) -> Result<(), HostError> {
    if let Some(items) = event["manual_plugins"].as_object() {
        state::change(host, |st| {
            for (id, version) in items {
                if let Some(version) = version.as_str() {
                    st.record(id.clone(), version.into(), false);
                    host.live().view().clear(&format!("plugin:{id}"));
                }
            }
        })
        .await?;
    }
    Ok(())
}

pub(crate) async fn operations<H: Host>(host: &H) -> Value {
    host.call(services::PLUGIN_REPOS, "operations", Value::Null)
        .await
        .unwrap_or_default()
}

pub(crate) async fn busy<H: Host>(host: &H) -> bool {
    let state = operations(host).await;
    let changed = host
        .live()
        .view()
        .launch_revision
        .take()
        .is_some_and(|revision| {
            state["revision"]
                .as_str()
                .is_some_and(|value| value != revision)
        });
    changed
        || ["syncing", "updating"]
            .iter()
            .any(|field| state[field].as_array().is_some_and(|ids| !ids.is_empty()))
}
