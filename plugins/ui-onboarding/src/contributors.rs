use crate::{
    host::{Host, HostError, decode},
    manifest::{SHELL, SURFACE},
};
use nacho_contracts::{services, ui::UiActionRes};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
pub(crate) struct Provider {
    pub plugin_id: String,
    pub service: String,
    slot: String,
    pub metadata: Metadata,
}

#[derive(Deserialize)]
pub(crate) struct Metadata {
    pub label: String,
    pub icon: String,
    #[serde(default)]
    pub runtime_id: String,
    #[serde(default)]
    kind: String,
    requires: Option<String>,
    pub probe_service: Option<String>,
}

impl Provider {
    pub async fn action(
        &self,
        host: &impl Host,
        id: &str,
        payload: Value,
    ) -> Result<Value, HostError> {
        let request = json!({"surface_id":SURFACE,"plugin_id":self.plugin_id,"service":self.service,"action_id":id,"payload":payload});
        let res: UiActionRes = decode(host.call(&self.service, "ui_action", request).await?)?;
        if res.ok && res.data["ok"] != false {
            Ok(res.data)
        } else {
            Err(HostError::new(
                "action_failed",
                res.message
                    .unwrap_or_else(|| "Could not complete setup.".into()),
            ))
        }
    }
}

pub(crate) struct Contributors {
    pub entry: Provider,
    pub compute: Option<Provider>,
    pub agents: Option<Provider>,
}

impl Contributors {
    pub async fn load(host: &impl Host) -> Option<Self> {
        let list = host
            .call(SHELL, "list_extensions", Value::Null)
            .await
            .ok()?;
        let status = host
            .call(services::KERNEL_CONTROL, "status", Value::Null)
            .await
            .unwrap_or_default();
        let mut providers: Vec<Provider> = list["slot_providers"]
            .as_array()?
            .iter()
            .filter(|p| {
                matches!(
                    p["slot"].as_str(),
                    Some("onboarding:entry" | "onboarding:step")
                )
            })
            .filter_map(|p| decode::<Provider>(p.clone()).ok())
            .filter(|p| {
                p.metadata.requires.as_ref().is_none_or(|s| {
                    status["active_services"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|id| id == s))
                })
            })
            .collect();
        let index = providers
            .iter()
            .position(|p| p.slot == "onboarding:entry" && !p.metadata.runtime_id.is_empty())?;
        let entry = providers.remove(index);
        let mut step = |kind: &str| {
            providers
                .iter()
                .position(|p| p.slot == "onboarding:step" && p.metadata.kind == kind)
                .map(|i| providers.remove(i))
        };
        Some(Self {
            entry,
            compute: step("compute"),
            agents: step("agents"),
        })
    }
}
