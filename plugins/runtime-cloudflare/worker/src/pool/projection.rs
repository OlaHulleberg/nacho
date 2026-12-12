use nacho_contracts::acp_remote::{AcpRemoteConfig, ListAcpRemoteRes};
use nacho_contracts::sandbox::{
    ListSandboxesRes, SandboxBudgetPolicy, SandboxPoolConfig, SandboxUsageSnapshot,
};
use nacho_contracts::services;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use worker::SqlStorage;

use super::ledger::{self, ACP, POLICY, read};

#[derive(Serialize)]
pub(super) struct Projection {
    revision: u64,
    policy: SandboxPoolConfig,
    active_host_id: String,
    idle_timeout_secs: u64,
    disabled_hosts: Vec<String>,
    disabled_harnesses: Vec<String>,
    enabled: Capabilities,
    period: String,
    providers: Vec<Provider>,
    acp_vm: Option<Binding>,
}

#[derive(Serialize, Default)]
struct Capabilities {
    sandboxes: Vec<String>,
    hosts: Vec<String>,
    harnesses: Vec<String>,
}

#[derive(Serialize)]
struct Provider {
    id: String,
    budget: SandboxBudgetPolicy,
    usage: SandboxUsageSnapshot,
    eligible: bool,
}

#[derive(Serialize, Deserialize)]
struct Binding {
    sandbox_id: String,
    #[serde(default)]
    verified_at_ms: u64,
    archive_after_ms: Option<u64>,
}

async fn list<T: Default + DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    input: Payload,
) -> Result<T, KernelError> {
    match kernel.call_service(service, "list", input).await {
        Ok(output) => output.parse_json(),
        Err(KernelError::ServiceNotFound(_)) => Ok(T::default()),
        Err(err) => Err(err),
    }
}

pub(super) async fn snapshot(
    kernel: &Kernel,
    sql: &SqlStorage,
    now_ms: Option<u64>,
) -> Result<Projection, KernelError> {
    let input = Payload::json(&serde_json::json!({"now_ms": now_ms}))?;
    let sandboxes: ListSandboxesRes = list(kernel, services::SANDBOXES, input).await?;
    let acp: ListAcpRemoteRes = list(kernel, services::ACP_REMOTE, Payload::empty()).await?;
    let cfg: AcpRemoteConfig = read(sql, ACP)?.unwrap_or_default();
    let enabled = Capabilities {
        sandboxes: sandboxes
            .providers
            .iter()
            .filter(|p| p.budget.enabled)
            .map(|p| p.provider.id.clone())
            .collect(),
        hosts: acp
            .hosts
            .into_iter()
            .filter(|h| h.enabled)
            .map(|h| h.id)
            .collect(),
        harnesses: acp
            .harnesses
            .into_iter()
            .filter(|h| h.enabled)
            .map(|h| h.id)
            .collect(),
    };
    let providers = sandboxes
        .providers
        .into_iter()
        .map(|view| Provider {
            id: view.provider.id,
            budget: view.budget,
            usage: view.usage,
            eligible: view.eligible,
        })
        .collect();
    Ok(Projection {
        revision: ledger::revision(sql)?,
        policy: read(sql, POLICY)?.unwrap_or_default(),
        active_host_id: cfg.active_host_id,
        idle_timeout_secs: cfg.idle_timeout_secs,
        disabled_hosts: cfg.disabled_hosts,
        disabled_harnesses: cfg.disabled_harnesses,
        enabled,
        period: sandboxes.period,
        providers,
        acp_vm: read::<Binding>(sql, ("acp_host_boat", "vm_state"))?
            .filter(|binding| !binding.sandbox_id.trim().is_empty()),
    })
}
