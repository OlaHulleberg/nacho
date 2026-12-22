use crate::cli::{self, Command};
use nacho_contracts::runtime::{
    RuntimeDeployPlan, RuntimeDeployResource, RuntimeDeployedResource, RuntimeDeploymentInventory,
};
use serde::Deserialize;
use serde_json::Value;

use crate::api::CloudflareConfig;
use crate::host::Host;
use crate::manifest::RUNTIME_ID;

const NACHO_PREFIX: &str = "nacho-host-cf";
const R2_BUCKET: &str = "nacho-storage";
const MAX_SANDBOX_ROWS: usize = 8;

#[derive(Debug, Default, Deserialize)]
struct ContainerInfoJson {
    #[serde(default)]
    version: u64,
    #[serde(default)]
    max_instances: u32,
    #[serde(default)]
    configuration: ContainerConfigJson,
    #[serde(default)]
    health: ContainerHealthJson,
}

#[derive(Debug, Default, Deserialize)]
struct ContainerConfigJson {
    #[serde(default)]
    vcpu: u32,
    #[serde(default)]
    memory: String,
    #[serde(default)]
    disk: ContainerDiskJson,
}

#[derive(Debug, Default, Deserialize)]
struct ContainerDiskJson {
    #[serde(default)]
    size: String,
}

#[derive(Debug, Default, Deserialize)]
struct ContainerHealthJson {
    #[serde(default)]
    instances: ContainerInstancesJson,
}

#[derive(Debug, Default, Deserialize)]
struct ContainerInstancesJson {
    #[serde(default)]
    active: u32,
    #[serde(default)]
    assigned: u32,
    #[serde(default)]
    healthy: u32,
    #[serde(default)]
    starting: u32,
}

#[derive(Debug, Deserialize)]
struct ContainerAppRow {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub state: String,
    #[serde(flatten)]
    info: ContainerInfoJson,
}

#[derive(Debug, Clone, Deserialize)]
struct SandboxInstanceRow {
    pub name: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub location: String,
}

pub(crate) fn deploy_plan() -> RuntimeDeployPlan {
    RuntimeDeployPlan {
        title: "Connect Nacho to your Cloudflare account".to_owned(),
        summary: "Checks for an existing Nacho deployment to reconnect, or deploys a private isolate Worker if none exists.".to_owned(),
        resources: vec![
            RuntimeDeployResource {
                kind: "Worker".to_owned(),
                name: NACHO_PREFIX.to_owned(),
                spec: "Agent loop, SSE streaming, and Tier 1 zero-container POSIX/JS isolate".to_owned(),
                cost_estimate: "$5/mo Workers Paid (or $0 Free isolate-only)".to_owned(),
            },
            RuntimeDeployResource {
                kind: "Durable Object".to_owned(),
                name: "NachoSessionDo".to_owned(),
                spec: "Per-thread SQLite storage and virtual workspace".to_owned(),
                cost_estimate: "~$0.15 / 1M requests".to_owned(),
            },
            RuntimeDeployResource {
                kind: "Container App".to_owned(),
                name: "nacho-host-cf-sandboxcontainer".to_owned(),
                spec: "Optional Linux microVM, deployed separately by CI".to_owned(),
                cost_estimate: "~$0.0001/sec active (~$0.36/hr) · $0 sleeping".to_owned(),
            },
            RuntimeDeployResource {
                kind: "R2 Bucket".to_owned(),
                name: R2_BUCKET.to_owned(),
                spec: "Optional /persist snapshots and shared Cargo cache".to_owned(),
                cost_estimate: "$0 up to 10 GB/mo ($0.015/GB-mo after, $0 egress)".to_owned(),
            },
        ],
        cost_notes: vec![
            "If Nacho is already deployed in your Cloudflare account, signing in reconnects this device without redeploying.".to_owned(),
            "Routine file & shell commands stay in Tier 1 isolates at $0 container cost; Linux containers only wake for native builds/tests (cargo, npm, pytest, git).".to_owned(),
            "You can inspect all Nacho-deployed resources and put active sandboxes to sleep anytime here.".to_owned(),
        ],
        confirm_label: "Sign in to Cloudflare".to_owned(),
        confirm_action: "confirm_deploy".to_owned(),
        cancel_action: Some("cancel_deploy".to_owned()),
    }
}

pub(crate) fn reconnect_plan(config: &CloudflareConfig) -> RuntimeDeployPlan {
    RuntimeDeployPlan {
        title: "Reconnect to your Cloudflare account".to_owned(),
        summary: format!(
            "Reuses your existing Nacho Worker ({}) and enrolls this device without deploying or modifying resources.",
            config.account
        ),
        resources: vec![RuntimeDeployResource {
            kind: "Worker".to_owned(),
            name: NACHO_PREFIX.to_owned(),
            spec: config.worker_url.clone(),
            cost_estimate: "Already deployed · $0 to reconnect".to_owned(),
        }],
        cost_notes: vec![
            "Your existing threads, agents, and settings will sync to this device automatically.".to_owned(),
        ],
        confirm_label: "Reconnect & sync this device".to_owned(),
        confirm_action: "reconnect_existing".to_owned(),
        cancel_action: Some("cancel_deploy".to_owned()),
    }
}

pub(crate) fn sync_update_state(
    inv: &mut RuntimeDeploymentInventory,
    config: &CloudflareConfig,
    state: &crate::sidebar_ui::WorkerUpdateState,
) {
    let outdated = config.available.is_some();
    inv.update_action = None;
    inv.update_label = None;
    inv.update_available = outdated;
    if let Some(worker) = inv.resources.iter_mut().find(|r| r.kind == "Worker") {
        let (status, tone, detail) = worker_status_fields(config, state, outdated);
        worker.status = status.to_owned();
        worker.tone = tone.to_owned();
        worker.detail = Some(detail);
    }
}

fn worker_status_fields(
    config: &CloudflareConfig,
    state: &crate::sidebar_ui::WorkerUpdateState,
    outdated: bool,
) -> (&'static str, &'static str, String) {
    use crate::sidebar_ui::WorkerUpdatePhase;
    let url = config.worker_url.as_str();
    let msg = state
        .message
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match state.phase {
        WorkerUpdatePhase::Updating => (
            "updating…",
            "accent",
            format!("{url} · updating Nacho runtime…"),
        ),
        WorkerUpdatePhase::Failed => (
            "update failed",
            "danger",
            msg.map_or_else(
                || format!("{url} · runtime update failed"),
                |text| format!("{url} · {text}"),
            ),
        ),
        _ if outdated => match msg {
            Some(text) => ("update deferred", "warning", format!("{url} · {text}")),
            None => (
                "update available",
                "warning",
                format!("{url} · newer Nacho runtime available"),
            ),
        },
        _ => ("deployed", "success", worker_detail(config)),
    }
}

pub(crate) fn baseline_inventory(config: &CloudflareConfig) -> RuntimeDeploymentInventory {
    let outdated = config.available.is_some();
    RuntimeDeploymentInventory {
        runtime_id: RUNTIME_ID.to_owned(),
        account: Some(config.account.clone()),
        endpoint: Some(config.worker_url.clone()),
        active_instances: 0,
        standby_instances: 0,
        total_instances: 0,
        resources: core_resources(config),
        refresh_action: Some("refresh_deployments".to_owned()),
        sleep_all_action: Some("sleep_all".to_owned()),
        update_action: None,
        update_label: None,
        update_available: outdated,
        note: Some(
            "Scoped strictly to Nacho deployments (nacho-host-cf*). Click Refresh to query live sandbox instances.".to_owned(),
        ),
    }
}

pub(crate) async fn fetch_inventory<H: Host>(
    host: &H,
    config: &CloudflareConfig,
) -> RuntimeDeploymentInventory {
    let mut resources = core_resources(config);
    let mut active_total = 0_u32;
    let mut standby_total = 0_u32;
    let mut total_instances = 0_u32;
    let Ok(account) = crate::identity::resolve(host, Some(config), false).await else {
        let mut inventory = baseline_inventory(config);
        inventory.note =
            Some("Sign in to the connected Cloudflare account to refresh inventory.".into());
        return inventory;
    };
    let apps = list_nacho_containers(host, &account.id).await;
    for app in &apps {
        let instances = list_container_instances(host, &account.id, &app.id).await;
        let active = active_count(&app.info.health.instances, &instances);
        let standby = app.info.health.instances.healthy;
        active_total = active_total.saturating_add(active);
        standby_total = standby_total.saturating_add(standby);
        total_instances = total_instances.saturating_add(instances.len() as u32);
        resources.push(container_app_resource(app, active, standby));
        append_sandbox_rows(&mut resources, &instances);
    }
    if let Some(bucket) = fetch_nacho_r2_bucket(host, &account.id).await {
        resources.push(bucket);
    }
    let outdated = config.available.is_some();
    RuntimeDeploymentInventory {
        runtime_id: RUNTIME_ID.to_owned(),
        account: Some(config.account.clone()),
        endpoint: Some(config.worker_url.clone()),
        active_instances: active_total,
        standby_instances: standby_total,
        total_instances,
        resources,
        refresh_action: Some("refresh_deployments".to_owned()),
        sleep_all_action: Some("sleep_all".to_owned()),
        update_action: None,
        update_label: None,
        update_available: outdated,
        note: Some(inventory_note(apps.len(), total_instances)),
    }
}

pub(crate) fn active_sandbox_names(inventory: &RuntimeDeploymentInventory) -> Vec<String> {
    inventory
        .resources
        .iter()
        .filter(|res| res.kind == "Sandbox" && is_active_state(&res.status))
        .map(|res| res.name.clone())
        .collect()
}

pub(crate) fn is_nacho_resource(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed == NACHO_PREFIX || trimmed.starts_with(&format!("{NACHO_PREFIX}-"))
}

fn worker_detail(config: &CloudflareConfig) -> String {
    if let Some(current) = &config.observed
        && let Some(release) = &current.release
    {
        return format!("{} · API {} · {}", config.worker_url, release.worker_api, release.build_id);
    }
    config.worker_url.clone()
}



fn core_resources(config: &CloudflareConfig) -> Vec<RuntimeDeployedResource> {
    let outdated = config.available.is_some();
    vec![
        RuntimeDeployedResource {
            kind: "Worker".to_owned(),
            name: NACHO_PREFIX.to_owned(),
            status: if outdated {
                "update available"
            } else {
                "deployed"
            }
            .to_owned(),
            detail: Some(if outdated {
                format!("{} · newer Nacho runtime available", config.worker_url)
            } else {
                worker_detail(config)
            }),
            tone: if outdated { "warning" } else { "success" }.to_owned(),
        },
        RuntimeDeployedResource {
            kind: "Durable Object".to_owned(),
            name: "NachoSessionDo".to_owned(),
            status: "bound".to_owned(),
            detail: Some("Per-thread SQLite + virtual workspace".to_owned()),
            tone: "success".to_owned(),
        },
    ]
}

fn container_app_resource(
    app: &ContainerAppRow,
    active: u32,
    standby: u32,
) -> RuntimeDeployedResource {
    let meta = &app.info;
    let detail = if meta.configuration.vcpu > 0 {
        Some(format!(
            "{} vCPU · {} · {} disk · v{} · max {}",
            meta.configuration.vcpu,
            meta.configuration.memory,
            meta.configuration.disk.size,
            meta.version,
            meta.max_instances
        ))
    } else {
        Some(format!("state: {}", app.state))
    };
    RuntimeDeployedResource {
        kind: "Container App".to_owned(),
        name: app.name.clone(),
        status: format!("{active} active · {standby} standby"),
        detail,
        tone: if active > 0 { "success" } else { "muted" }.to_owned(),
    }
}

fn append_sandbox_rows(out: &mut Vec<RuntimeDeployedResource>, instances: &[SandboxInstanceRow]) {
    let mut sorted = instances.to_vec();
    sorted.sort_by(|a, b| {
        let a_active = is_active_state(&a.state);
        let b_active = is_active_state(&b.state);
        b_active.cmp(&a_active).then_with(|| a.name.cmp(&b.name))
    });
    for row in sorted.into_iter().take(MAX_SANDBOX_ROWS) {
        let active = is_active_state(&row.state);
        let loc = if row.location.is_empty() || row.location == "-" {
            None
        } else {
            Some(format!("region {}", row.location))
        };
        out.push(RuntimeDeployedResource {
            kind: "Sandbox".to_owned(),
            name: row.name,
            status: if active {
                row.state
            } else {
                "sleeping".to_owned()
            },
            detail: loc,
            tone: if active { "success" } else { "muted" }.to_owned(),
        });
    }
}

fn active_count(counts: &ContainerInstancesJson, instances: &[SandboxInstanceRow]) -> u32 {
    let from_instances = instances
        .iter()
        .filter(|row| is_active_state(&row.state))
        .count() as u32;
    from_instances
        .max(counts.active)
        .max(counts.assigned)
        .max(counts.starting)
}

fn is_active_state(state: &str) -> bool {
    matches!(
        state.trim().to_ascii_lowercase().as_str(),
        "running" | "active" | "healthy" | "starting" | "assigned" | "awake"
    )
}

fn inventory_note(app_count: usize, sandbox_count: u32) -> String {
    if app_count == 0 {
        "Scoped strictly to Nacho deployments (nacho-host-cf*). Running in Tier 1 isolate-only mode (no Linux container apps deployed).".to_owned()
    } else {
        format!(
            "Scoped strictly to Nacho deployments (nacho-host-cf*). {sandbox_count} recorded sandbox instance(s); other deployments in your account are excluded."
        )
    }
}

async fn query<H: Host>(host: &H, account: &str, command: Command<'_>) -> Option<Value> {
    let output = cli::run(host, account, command).await.ok()?;
    let mut value: Value = serde_json::from_str(&output).ok()?;
    Some(value.get_mut("result").map(Value::take).unwrap_or(value))
}

fn rows<T: serde::de::DeserializeOwned>(value: Value, key: &str) -> Vec<T> {
    value
        .get(key)
        .unwrap_or(&value)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| serde_json::from_value(item.clone()).ok())
        .collect()
}

async fn list_nacho_containers<H: Host>(host: &H, account: &str) -> Vec<ContainerAppRow> {
    let apps = query(host, account, Command::Containers)
        .await
        .unwrap_or_default();
    rows::<ContainerAppRow>(apps, "applications")
        .into_iter()
        .filter(|app| {
            is_nacho_resource(&app.name)
                && !app.id.is_empty()
                && app
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
        .collect()
}

async fn list_container_instances<H: Host>(
    host: &H,
    account: &str,
    id: &str,
) -> Vec<SandboxInstanceRow> {
    let result = query(host, account, Command::Instances(id))
        .await
        .unwrap_or_default();
    rows(result, "instances")
}

async fn fetch_nacho_r2_bucket<H: Host>(
    host: &H,
    account: &str,
) -> Option<RuntimeDeployedResource> {
    let value = query(host, account, Command::Buckets).await?;
    let present = rows::<Value>(value, "buckets")
        .iter()
        .any(|bucket| bucket["name"] == R2_BUCKET);
    present.then(|| RuntimeDeployedResource {
        kind: "R2 Bucket".to_owned(),
        name: R2_BUCKET.to_owned(),
        status: "active".to_owned(),
        detail: Some("/persist snapshots and shared Cargo cache".to_owned()),
        tone: "success".to_owned(),
    })
}

pub(crate) async fn append_boat<H: Host>(
    host: &H,
    config: &CloudflareConfig,
    inv: &mut RuntimeDeploymentInventory,
) {
    if !config
        .observed
        .as_ref()
        .is_some_and(|obs| obs.boat_inventory())
    {
        return;
    }
    let url = format!("{}/pool/manage", config.worker_url.trim_end_matches('/'));
    let req =
        serde_json::json!({"service":"service.sandbox.boat","method":"inventory","input":null});
    let report: Result<Value, _> = crate::api::post_json(host, config, &url, &req).await;
    let Some(rows) = report.as_ref().ok().and_then(|r| r["resources"].as_array()) else {
        inv.resources.push(RuntimeDeployedResource {
            kind: "Boat".into(),
            name: "Pool inventory".into(),
            status: "unavailable".into(),
            detail: None,
            tone: "muted".into(),
        });
        return;
    };
    inv.resources.extend(rows.iter().filter_map(boat_resource));
}

fn boat_resource(row: &Value) -> Option<RuntimeDeployedResource> {
    let kind = match row["kind"].as_str()? {
        "vm" => "Boat VM",
        "snapshot" => "Boat snapshot",
        "saved_snapshot" => "Boat backup",
        _ => return None,
    };
    let status = row["classification"].as_str()?;
    let detail = ["role", "state", "source"]
        .into_iter()
        .filter_map(|k| row[k].as_str())
        .collect::<Vec<_>>()
        .join(" · ");
    Some(RuntimeDeployedResource {
        kind: kind.into(),
        name: row["id"].as_str()?.into(),
        status: status.into(),
        detail: (!detail.is_empty()).then_some(detail),
        tone: match status {
            "dirty" | "ambiguous" => "warning",
            "owned_active" | "pinned" => "success",
            _ => "muted",
        }
        .into(),
    })
}
