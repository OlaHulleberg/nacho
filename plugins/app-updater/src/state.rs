use nacho_contracts::app_update::{AppEnvironment, AvailableUpdate};
use nacho_contracts::services;
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvPutReq};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{DEFAULT_FEED_URL, NAMESPACE, STATE_KEY, default_pubkey};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UpdaterState {
    #[serde(default = "default_feed_url")]
    pub feed_url: String,
    #[serde(default = "default_pubkey_owned")]
    pub pubkey: String,
    #[serde(default = "default_true", alias = "auto_check")]
    pub auto_update: bool,
    #[serde(default)]
    pub held: BTreeSet<String>,
    #[serde(default)]
    pub last_checked: Option<u64>,
    #[serde(default)]
    pub history: Vec<History>,
    #[serde(default)]
    pub installed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_env: Option<AppEnvironment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<AvailableUpdate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct History {
    pub label: String,
    pub version: String,
    pub at: u64,
    pub background: bool,
}

pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

impl UpdaterState {
    pub fn record(&mut self, label: String, version: String, background: bool) {
        self.history.insert(
            0,
            History {
                label,
                version,
                at: now(),
                background,
            },
        );
        self.history.truncate(20);
        if background {
            self.installed = self.installed.saturating_add(1);
        }
    }
    pub fn allows(&self, key: &str) -> bool {
        self.auto_update && !self.held.contains(key)
    }
}

fn default_feed_url() -> String {
    DEFAULT_FEED_URL.to_owned()
}

fn default_pubkey_owned() -> String {
    default_pubkey().to_owned()
}

fn default_true() -> bool {
    true
}

impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            feed_url: default_feed_url(),
            pubkey: default_pubkey_owned(),
            auto_update: true,
            held: BTreeSet::new(),
            last_checked: None,
            history: Vec::new(),
            installed: 0,
            dismissed_version: None,
            last_env: None,
            available: None,
        }
    }
}

impl UpdaterState {
    pub(crate) fn effective_feed_url(&self) -> String {
        let trimmed = self.feed_url.trim();
        if trimmed.is_empty() {
            DEFAULT_FEED_URL.to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    pub(crate) fn effective_pubkey(&self) -> String {
        let trimmed = self.pubkey.trim();
        if trimmed.is_empty() {
            default_pubkey().trim().to_owned()
        } else {
            trimmed.to_owned()
        }
    }

    pub(crate) fn installable_update(&self) -> Option<&AvailableUpdate> {
        let env = self.last_env.as_ref()?;
        let update = self.available.as_ref()?;
        (env.self_update_supported
            && update.current_version == env.current_version
            && update.version != env.current_version
            && !self.effective_pubkey().is_empty())
        .then_some(update)
    }

    pub(crate) fn visible_banner_update(&self) -> Option<&AvailableUpdate> {
        self.installable_update()
            .filter(|update| self.dismissed_version.as_deref() != Some(&update.version))
    }
}

async fn get<H: Host>(host: &H, namespace: &str, key: &str) -> Result<Value, HostError> {
    let req = KvGetReq {
        namespace: namespace.into(),
        key: key.into(),
    };
    let res: KvGetRes = call_json(host, services::STORAGE, "kv_get", &req).await?;
    Ok(res.value.unwrap_or_default())
}

pub(crate) async fn load<H: Host>(host: &H) -> Result<UpdaterState, HostError> {
    let mut value = get(host, NAMESPACE, STATE_KEY).await?;
    if value.is_null() {
        value = json!({});
    }
    if !value.is_object() {
        return Err(HostError::new(
            "invalid_state",
            "Cannot read update preferences.",
        ));
    }
    if value.get("auto_update").is_none() {
        let old = get(host, "plugin_repos", "settings").await?;
        value["auto_update"] = json!(value["auto_check"] != false && old["auto_update"] != false);
    }
    if let Some(map) = value.as_object_mut() {
        map.remove("auto_check");
    }
    decode(value)
}

pub(crate) async fn change<H: Host>(
    host: &H,
    edit: impl FnOnce(&mut UpdaterState),
) -> Result<UpdaterState, HostError> {
    let _lock = host.live().writes.lock().await;
    let mut state = load(host).await?;
    edit(&mut state);
    save(host, &state).await?;
    Ok(state)
}

pub(crate) async fn save<H: Host>(host: &H, state: &UpdaterState) -> Result<(), HostError> {
    let req = KvPutReq {
        namespace: NAMESPACE.to_owned(),
        key: STATE_KEY.to_owned(),
        value: encode(state)?,
    };
    call_void(host, services::STORAGE, "kv_put", &req).await
}

pub(crate) async fn fetch_env<H: Host>(host: &H) -> Option<AppEnvironment> {
    call_json(host, services::APP_UPDATE, "get_environment", &json!({}))
        .await
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::app_update::InstallKind;

    fn sample_update(version: &str) -> AvailableUpdate {
        AvailableUpdate {
            current_version: "0.1.0".to_owned(),
            version: version.to_owned(),
            pub_date: None,
            notes: None,
            target: "linux-x86_64".to_owned(),
            format: "appimage".to_owned(),
            download_url: "https://example.com/app.AppImage".to_owned(),
        }
    }

    #[test]
    fn banner_hides_for_flatpak_and_dismissed_version() {
        let mut st = UpdaterState {
            available: Some(sample_update("0.2.0")),
            last_env: Some(AppEnvironment {
                current_version: "0.1.0".to_owned(),
                target: Some("linux-x86_64".to_owned()),
                install_kind: InstallKind::Flatpak,
                self_update_supported: false,
                managed_hint: Some("Managed by Flatpak".to_owned()),
            }),
            ..UpdaterState::default()
        };
        assert!(st.visible_banner_update().is_none());

        st.last_env = Some(AppEnvironment {
            current_version: "0.1.0".to_owned(),
            target: Some("linux-x86_64".to_owned()),
            install_kind: InstallKind::AppImage,
            self_update_supported: true,
            managed_hint: None,
        });
        assert_eq!(
            st.visible_banner_update().map(|u| u.version.as_str()),
            Some("0.2.0")
        );

        st.dismissed_version = Some("0.2.0".to_owned());
        assert!(st.visible_banner_update().is_none());

        st.available = Some(sample_update("0.3.0"));
        assert_eq!(
            st.visible_banner_update().map(|u| u.version.as_str()),
            Some("0.3.0")
        );
    }
}
