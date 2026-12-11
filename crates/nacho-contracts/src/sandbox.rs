use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::exec::{ExecRequest, ExecResult};
use crate::runtime::ComputeStatus;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxReadiness {
    #[default]
    Ready,
    NeedsAuth,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadBalanceStrategy {
    #[default]
    HeadroomWeighted,
    RoundRobin,
    PriorityFailover,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    #[default]
    Estimated,
    Reconciled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxRateCard {
    #[serde(default)]
    pub vcpu: f64,
    #[serde(default)]
    pub memory_gib: f64,
    #[serde(default)]
    pub disk_gb: f64,
    #[serde(default)]
    pub hourly_cost_cents: f64,
    #[serde(default = "default_multiplier")]
    pub vm_rate_multiplier: f64,
    #[serde(default)]
    pub per_vcpu_sec_microcents: u64,
    #[serde(default)]
    pub per_gib_sec_microcents: u64,
    #[serde(default)]
    pub per_disk_gb_sec_microcents: u64,
}

impl Default for SandboxRateCard {
    fn default() -> Self {
        Self {
            vcpu: 0.0,
            memory_gib: 0.0,
            disk_gb: 0.0,
            hourly_cost_cents: 0.0,
            vm_rate_multiplier: 1.0,
            per_vcpu_sec_microcents: 0,
            per_gib_sec_microcents: 0,
            per_disk_gb_sec_microcents: 0,
        }
    }
}

fn default_multiplier() -> f64 {
    1.0
}

fn default_true() -> bool {
    true
}

fn default_weight() -> u32 {
    100
}

fn default_safety_margin() -> u8 {
    90
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxBudgetPolicy {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_overage: bool,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_safety_margin")]
    pub safety_margin_pct: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_overage_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_vm_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_credits_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_vcpu_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_gib_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_disk_gb_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_label: Option<String>,
}

impl Default for SandboxBudgetPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            allow_overage: false,
            weight: default_weight(),
            safety_margin_pct: default_safety_margin(),
            max_overage_cents: None,
            max_concurrent: None,
            included_vm_seconds: None,
            included_credits_cents: None,
            included_vcpu_seconds: None,
            included_gib_seconds: None,
            included_disk_gb_seconds: None,
            plan_label: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxUsageSnapshot {
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub active_seconds: u64,
    #[serde(default)]
    pub billed_vm_seconds: u64,
    #[serde(default)]
    pub vcpu_seconds: u64,
    #[serde(default)]
    pub gib_seconds: u64,
    #[serde(default)]
    pub disk_gb_seconds: u64,
    #[serde(default)]
    pub estimated_spend_cents: u64,
    #[serde(default)]
    pub overage_spend_cents: u64,
    #[serde(default = "default_full_pct")]
    pub remaining_included_pct: u8,
    #[serde(default)]
    pub active_instances: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciled_included_vm_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciled_remaining_vm_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciled_period_end: Option<String>,
    #[serde(default)]
    pub source: UsageSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Default for SandboxUsageSnapshot {
    fn default() -> Self {
        Self {
            period: String::new(),
            active_seconds: 0,
            billed_vm_seconds: 0,
            vcpu_seconds: 0,
            gib_seconds: 0,
            disk_gb_seconds: 0,
            estimated_spend_cents: 0,
            overage_spend_cents: 0,
            remaining_included_pct: 100,
            active_instances: 0,
            reconciled_included_vm_seconds: None,
            reconciled_remaining_vm_seconds: None,
            reconciled_period_end: None,
            source: UsageSource::Estimated,
            checked_at_ms: None,
            note: None,
        }
    }
}

fn default_full_pct() -> u8 {
    100
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxUsageDelta {
    #[serde(default)]
    pub active_seconds: u64,
    #[serde(default)]
    pub billed_vm_seconds: u64,
    #[serde(default)]
    pub vcpu_seconds: u64,
    #[serde(default)]
    pub gib_seconds: u64,
    #[serde(default)]
    pub disk_gb_seconds: u64,
    #[serde(default)]
    pub estimated_spend_cents: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxConfigField {
    pub key: String,
    pub label: String,
    pub placeholder: String,
    pub action: String,
    #[serde(default)]
    pub secret: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxActionButton {
    pub id: String,
    pub label: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default)]
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxProvider {
    pub id: String,
    pub plugin_id: String,
    pub service: String,
    pub label: String,
    pub icon: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_id: Option<String>,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub readiness: SandboxReadiness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_spec: Option<String>,
    #[serde(default)]
    pub supports_usage_probe: bool,
    #[serde(default)]
    pub default_budget: SandboxBudgetPolicy,
    #[serde(default)]
    pub rate_card: SandboxRateCard,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_fields: Vec<SandboxConfigField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<SandboxActionButton>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxPoolConfig {
    #[serde(default)]
    pub strategy: LoadBalanceStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_provider_id: Option<String>,
    #[serde(default)]
    pub budgets: BTreeMap<String, SandboxBudgetPolicy>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SandboxProviderView {
    pub provider: SandboxProvider,
    pub budget: SandboxBudgetPolicy,
    pub usage: SandboxUsageSnapshot,
    pub eligible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligibility_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegisterSandboxReq {
    pub provider: SandboxProvider,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnregisterSandboxReq {
    pub id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ListSandboxesRes {
    #[serde(default)]
    pub strategy: LoadBalanceStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_provider_id: Option<String>,
    #[serde(default)]
    pub period: String,
    #[serde(default)]
    pub providers: Vec<SandboxProviderView>,
    #[serde(default)]
    pub session_assignments: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetSandboxStrategyReq {
    pub strategy: LoadBalanceStrategy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_provider_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetSandboxBudgetReq {
    pub provider_id: String,
    pub budget: SandboxBudgetPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetSandboxUsageReq {
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordSandboxUsageReq {
    pub provider_id: String,
    pub delta: SandboxUsageDelta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectSandboxReq {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_provider_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectSandboxRes {
    pub provider: SandboxProvider,
    pub budget: SandboxBudgetPolicy,
    pub usage: SandboxUsageSnapshot,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeSandboxUsageReq {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxProbeRes {
    #[serde(default)]
    pub active_instances: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billed_vm_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vcpu_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gib_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gb_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_spend_cents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub included_vm_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_vm_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period_end: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_start: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProbeSandboxUsageRes {
    #[serde(default)]
    pub checked: Vec<SandboxProviderView>,
    #[serde(default)]
    pub errors: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxExecReq {
    pub exec: ExecRequest,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub pending_deletes: Vec<String>,
    #[serde(default)]
    pub synced_hashes: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxExecRes {
    pub result: ExecResult,
    #[serde(default)]
    pub provider_id: String,
    #[serde(default)]
    pub usage: SandboxUsageDelta,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute_status: Option<ComputeStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxSessionReq {
    pub session_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxCliAuthState {
    #[default]
    Unavailable,
    NotInstalled,
    NotAuthenticated,
    Authenticated,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxConnectProbeRes {
    #[serde(default)]
    pub cli_state: SandboxCliAuthState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_cli_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_cli_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_auth_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cli_auth_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SandboxPoolSyncPayload {
    pub pool: SandboxPoolConfig,
    #[serde(default)]
    pub usage: BTreeMap<String, SandboxUsageSnapshot>,
    #[serde(default)]
    pub provider_configs: BTreeMap<String, Value>,
}
