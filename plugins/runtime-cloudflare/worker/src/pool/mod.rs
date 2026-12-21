pub(crate) mod access;
#[cfg(target_arch = "wasm32")]
mod bridge;
pub(crate) mod deploy_lease;
pub(crate) mod error;
#[cfg(target_arch = "wasm32")]
mod management;
#[cfg(target_arch = "wasm32")]
pub(crate) use access::blocked;
#[cfg(target_arch = "wasm32")]
pub(crate) use bridge::{Bridge, connection, grant, workspace_proof};
#[cfg(target_arch = "wasm32")]
mod ledger;
#[cfg(any(test, target_arch = "wasm32"))]
mod projection;
#[cfg(target_arch = "wasm32")]
pub(crate) use projection::setup;
#[cfg(target_arch = "wasm32")]
mod rpc;
mod session_runtime;
pub(crate) mod updates;

#[cfg(target_arch = "wasm32")]
pub(crate) use ledger::{legacy_change, revision};
#[cfg(target_arch = "wasm32")]
pub(crate) use rpc::usage_request;

#[cfg(target_arch = "wasm32")]
pub(crate) struct Runtime<'a> {
    pub kernel: &'a nacho_kernel::Kernel,
    pub state: &'a worker::State,
    pub env: &'a worker::Env,
    pub owner: &'a crate::alarm::Owner,
    pub updates: &'a std::rc::Rc<updates::Coordinator>,
    pub last_turn: &'a std::rc::Rc<std::cell::Cell<Option<u64>>>,
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn dispatch(
    runtime: &Runtime<'_>,
    method: &str,
    req: &mut worker::Request,
) -> Result<worker::Response, nacho_kernel::KernelError> {
    if method == "deploy-lease" {
        return deploy_lease::dispatch(runtime, req).await;
    }
    rpc::dispatch(runtime, method, req).await
}

use std::collections::BTreeMap;

use nacho_contracts::sandbox::{LoadBalanceStrategy, SandboxBudgetPolicy, SandboxPoolConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    expected_revision: u64,
    operation_id: String,
    patch: Patch,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, default)]
struct Patch {
    strategy: Option<LoadBalanceStrategy>,
    #[serde(
        default,
        deserialize_with = "pin",
        skip_serializing_if = "Option::is_none"
    )]
    pinned_provider_id: Option<Option<String>>,
    budgets: BTreeMap<String, Option<SandboxBudgetPolicy>>,
    active_host_id: Option<String>,
    idle_timeout_secs: Option<u64>,
    disabled_hosts: Option<Vec<String>>,
    disabled_harnesses: Option<Vec<String>>,
}

fn pin<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<Option<String>>, D::Error> {
    Option::deserialize(de).map(Some)
}

impl Patch {
    fn sandbox(&self) -> bool {
        self.strategy.is_some() || self.pinned_provider_id.is_some() || !self.budgets.is_empty()
    }

    fn acp(&self) -> bool {
        self.active_host_id.is_some()
            || self.idle_timeout_secs.is_some()
            || self.disabled_hosts.is_some()
            || self.disabled_harnesses.is_some()
    }

    fn valid(&self) -> bool {
        (self.sandbox() || self.acp())
            && self
                .idle_timeout_secs
                .is_none_or(|v| (60..=86_400).contains(&v))
            && self
                .active_host_id
                .as_ref()
                .is_none_or(|id| !id.trim().is_empty())
            && self.budgets.iter().all(|(id, policy)| {
                !id.trim().is_empty() && policy.as_ref().is_none_or(|p| p.safety_margin_pct <= 100)
            })
    }

    fn update_pool(self, mut pool: SandboxPoolConfig) -> SandboxPoolConfig {
        if let Some(strategy) = self.strategy {
            pool.strategy = strategy;
        }
        if let Some(pin) = self.pinned_provider_id {
            pool.pinned_provider_id = pin;
        }
        for (id, budget) in self.budgets {
            if let Some(policy) = budget {
                pool.budgets.insert(id, policy);
            } else {
                pool.budgets.remove(&id);
            }
        }
        pool
    }

    fn update_acp(&self, mut config: Value) -> Value {
        if let Some(id) = &self.active_host_id {
            config["active_host_id"] = id.clone().into();
        }
        if let Some(timeout) = self.idle_timeout_secs {
            config["idle_timeout_secs"] = timeout.into();
        }
        if let Some(hosts) = &self.disabled_hosts {
            config["disabled_hosts"] = hosts.clone().into();
        }
        if let Some(harnesses) = &self.disabled_harnesses {
            config["disabled_harnesses"] = harnesses.clone().into();
        }
        config
    }
}

fn fingerprint(method: &str, request: &impl Serialize) -> Result<String, serde_json::Error> {
    let bytes = serde_json::to_vec(&(method, request))?;
    Ok(hex_lower(Sha256::digest(bytes)))
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn patch_preserves_untouched_settings_and_distinguishes_clear_from_omit()
    -> serde_json::Result<()> {
        let pool = SandboxPoolConfig {
            pinned_provider_id: Some("alpha".into()),
            ..Default::default()
        };
        let acp = json!({"static_http": {"bearer_token": "fixture"}, "unknown": 1});
        let patch: Patch = serde_json::from_value(json!({"idle_timeout_secs": 120}))?;
        assert!(patch.valid());
        let changed = patch.update_acp(acp.clone());
        assert_eq!(changed["static_http"], acp["static_http"]);
        assert_eq!(changed["unknown"], 1);
        assert_eq!(changed["idle_timeout_secs"], 120);
        let clear: Patch =
            serde_json::from_value(json!({"idle_timeout_secs":120,"pinned_provider_id":null}))?;
        assert_ne!(fingerprint("apply", &patch)?, fingerprint("apply", &clear)?);
        assert_eq!(patch.update_pool(pool.clone()), pool);
        assert!(clear.update_pool(pool).pinned_provider_id.is_none());
        Ok(())
    }

    #[test]
    fn retries_require_the_same_edit_and_method() -> serde_json::Result<()> {
        let mut edit: Edit = serde_json::from_value(json!({
            "operation_id": "edit-42",
            "expected_revision": 7,
            "patch": {"strategy": "manual"}
        }))?;
        let digest = fingerprint("apply", &edit)?;
        assert_eq!(digest, fingerprint("apply", &edit)?);
        assert_ne!(digest, fingerprint("record_usage", &edit)?);
        edit.expected_revision += 1;
        assert_ne!(digest, fingerprint("apply", &edit)?);
        Ok(())
    }

    #[test]
    fn patch_rejects_unmanaged_fields_and_empty_edits() {
        assert!(serde_json::from_value::<Patch>(json!({"sandbox_id":"other"})).is_err());
        assert!(!Patch::default().valid());
    }
}

