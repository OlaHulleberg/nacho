use futures_util::future::join;
use nacho_contracts::acp_remote::{AcpRemoteConfig, ListAcpRemoteRes};
use nacho_contracts::sandbox::{
    ListSandboxesRes, SandboxBudgetPolicy, SandboxPoolConfig, SandboxUsageSnapshot,
};
use nacho_contracts::services;
use nacho_kernel::{Kernel, KernelError, Payload};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
#[cfg(target_arch = "wasm32")]
use worker::SqlStorage;

#[cfg(target_arch = "wasm32")]
use super::ledger::{self, ACP, POLICY, read};

#[derive(Debug, PartialEq, Serialize)]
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

#[derive(Debug, PartialEq, Serialize, Default)]
struct Capabilities {
    sandboxes: Vec<String>,
    hosts: Vec<String>,
    harnesses: Vec<String>,
}

#[derive(Debug, PartialEq, Serialize)]
struct Provider {
    id: String,
    budget: SandboxBudgetPolicy,
    usage: SandboxUsageSnapshot,
    eligible: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Binding {
    sandbox_id: String,
    #[serde(default)]
    verified_at_ms: u64,
    archive_after_ms: Option<u64>,
}

struct ProjectionInputs {
    revision: u64,
    policy: SandboxPoolConfig,
    cfg: AcpRemoteConfig,
    sandboxes: ListSandboxesRes,
    acp: ListAcpRemoteRes,
    acp_vm: Option<Binding>,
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

async fn fetch_lists(
    kernel: &Kernel,
    now_ms: Option<u64>,
) -> Result<(ListSandboxesRes, ListAcpRemoteRes), KernelError> {
    let input = Payload::json(&serde_json::json!({"now_ms": now_ms}))?;
    let (sandboxes, acp) = join(
        list::<ListSandboxesRes>(kernel, services::SANDBOXES, input),
        list::<ListAcpRemoteRes>(kernel, services::ACP_REMOTE, Payload::empty()),
    )
    .await;
    Ok((sandboxes?, acp?))
}

#[cfg(target_arch = "wasm32")]
pub(crate) async fn setup(kernel: &Kernel) -> Result<serde_json::Value, KernelError> {
    use nacho_contracts::{acp_remote::AcpAuthState, sandbox::SandboxReadiness};
    let (sandboxes, acp) = fetch_lists(kernel, None).await?;
    let ready = sandboxes.providers.iter().any(|view| {
        view.provider.id == "boat" && view.provider.readiness == SandboxReadiness::Ready
    });
    let signed: Vec<_> = acp
        .auth_statuses
        .into_iter()
        .filter(|status| status.state == AcpAuthState::SignedIn)
        .map(|status| status.harness_id)
        .collect();
    Ok(serde_json::json!({"boat_ready":ready,"signed_in_harnesses":signed}))
}

fn build_projection(inputs: ProjectionInputs) -> Projection {
    let enabled = Capabilities {
        sandboxes: inputs
            .sandboxes
            .providers
            .iter()
            .filter(|p| p.budget.enabled)
            .map(|p| p.provider.id.clone())
            .collect(),
        hosts: inputs
            .acp
            .hosts
            .into_iter()
            .filter(|h| h.enabled)
            .map(|h| h.id)
            .collect(),
        harnesses: inputs
            .acp
            .harnesses
            .into_iter()
            .filter(|h| h.enabled)
            .map(|h| h.id)
            .collect(),
    };
    let providers = inputs
        .sandboxes
        .providers
        .into_iter()
        .map(|view| Provider {
            id: view.provider.id,
            budget: view.budget,
            usage: view.usage,
            eligible: view.eligible,
        })
        .collect();
    Projection {
        revision: inputs.revision,
        policy: inputs.policy,
        active_host_id: inputs.cfg.active_host_id,
        idle_timeout_secs: inputs.cfg.idle_timeout_secs,
        disabled_hosts: inputs.cfg.disabled_hosts,
        disabled_harnesses: inputs.cfg.disabled_harnesses,
        enabled,
        period: inputs.sandboxes.period,
        providers,
        acp_vm: inputs
            .acp_vm
            .filter(|binding| !binding.sandbox_id.trim().is_empty()),
    }
}

#[cfg(target_arch = "wasm32")]
pub(super) async fn snapshot(
    kernel: &Kernel,
    sql: &SqlStorage,
    now_ms: Option<u64>,
) -> Result<Projection, KernelError> {
    let (sandboxes, acp) = fetch_lists(kernel, now_ms).await?;
    let cfg: AcpRemoteConfig = read(sql, ACP)?.unwrap_or_default();
    Ok(build_projection(ProjectionInputs {
        revision: ledger::revision(sql)?,
        policy: read(sql, POLICY)?.unwrap_or_default(),
        cfg,
        sandboxes,
        acp,
        acp_vm: read::<Binding>(sql, ("acp_host_boat", "vm_state"))?,
    }))
}
