use nacho_contracts::projects::{ShellRunReq, ShellRunRes};
use nacho_contracts::runtime::{
    RuntimeDeployPlan, RuntimeDeployResource, RuntimeDeployedResource, RuntimeDeploymentInventory,
};
use nacho_contracts::services;
use serde::Deserialize;

use crate::api::CloudflareConfig;
use crate::host::{Host, call_json};
use crate::manifest::RUNTIME_ID;

const NACHO_PREFIX: &str = "nacho-host-cf";
const R2_BUCKET: &str = "nacho-storage";
const WRANGLER_TIMEOUT_MS: u64 = 30_000;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContainerAppRow {
    pub id: String,
    pub name: String,
    pub state: String,
    pub live_instances: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SandboxInstanceRow {
    pub name: String,
    pub state: String,
    pub location: String,
}

pub(crate) fn deploy_plan() -> RuntimeDeployPlan {
    RuntimeDeployPlan {
        title: "Deploy Nacho to your Cloudflare account".to_owned(),
        summary: "Deploys a private Worker and optional on-demand Linux containers into your own Cloudflare account, gated by a locally generated 256-bit Bearer token. Nothing is shared with other users.".to_owned(),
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
                spec: "Linux microVM (2 vCPU, 8 GiB RAM, 20 GB local disk) · auto-sleeps after 10m idle".to_owned(),
                cost_estimate: "~$0.0001/sec active (~$0.36/hr) · $0 sleeping".to_owned(),
            },
            RuntimeDeployResource {
                kind: "R2 Bucket".to_owned(),
                name: R2_BUCKET.to_owned(),
                spec: "Expiring /persist snapshots (7d TTL) & shared Cargo cache (14d TTL)".to_owned(),
                cost_estimate: "$0 up to 10 GB/mo ($0.015/GB-mo after, $0 egress)".to_owned(),
            },
            RuntimeDeployResource {
                kind: "Secret".to_owned(),
                name: "NACHO_API_TOKEN".to_owned(),
                spec: "Random 256-bit Bearer token stored only on your Worker and this machine".to_owned(),
                cost_estimate: "$0".to_owned(),
            },
        ],
        cost_notes: vec![
            "Routine file & shell commands stay in Tier 1 isolates at $0 container cost; Linux containers only wake for native builds/tests (cargo, npm, pytest, git).".to_owned(),
            "No Docker or Workers Paid plan? Nacho automatically falls back to Tier 1 isolate-only mode with zero container billing.".to_owned(),
            "You can inspect all Nacho-deployed resources and put active sandboxes to sleep anytime here.".to_owned(),
        ],
        confirm_label: "Sign in & deploy to my Cloudflare".to_owned(),
        confirm_action: "confirm_deploy".to_owned(),
        cancel_action: Some("cancel_deploy".to_owned()),
    }
}

pub(crate) fn sync_update_state(
    inv: &mut RuntimeDeploymentInventory,
    config: &CloudflareConfig,
) {
    let outdated = worker_outdated(config);
    inv.update_action = Some("update_worker".to_owned());
    inv.update_label = Some(update_button_label(outdated).to_owned());
    inv.update_available = outdated;
    if let Some(worker) = inv.resources.iter_mut().find(|r| r.kind == "Worker") {
        worker.status = if outdated { "update available" } else { "deployed" }.to_owned();
        worker.tone = if outdated { "warning" } else { "success" }.to_owned();
        worker.detail = Some(if outdated {
            format!("{} · newer Nacho runtime available", config.worker_url)
        } else {
            config.worker_url.clone()
        });
    }
}

pub(crate) fn baseline_inventory(config: &CloudflareConfig) -> RuntimeDeploymentInventory {
    let outdated = worker_outdated(config);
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
        update_action: Some("update_worker".to_owned()),
        update_label: Some(update_button_label(outdated).to_owned()),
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
    let apps = list_nacho_containers(host).await;
    for app in &apps {
        let info = container_info(host, &app.id).await;
        let instances = list_container_instances(host, &app.id).await;
        let active = active_count(info.as_ref(), &instances, app.live_instances);
        let standby = info.as_ref().map_or(0, |i| i.health.instances.healthy);
        active_total = active_total.saturating_add(active);
        standby_total = standby_total.saturating_add(standby);
        total_instances = total_instances.saturating_add(instances.len() as u32);
        resources.push(container_app_resource(app, info.as_ref(), active, standby));
        append_sandbox_rows(&mut resources, &instances);
    }
    if let Some(bucket) = fetch_nacho_r2_bucket(host).await {
        resources.push(bucket);
    }
    let outdated = worker_outdated(config);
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
        update_action: Some("update_worker".to_owned()),
        update_label: Some(update_button_label(outdated).to_owned()),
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

pub(crate) fn parse_containers_list(output: &str) -> Vec<ContainerAppRow> {
    let mut rows = Vec::new();
    for cells in parse_table_rows(output) {
        if cells.len() < 4 || cells[0].eq_ignore_ascii_case("ID") {
            continue;
        }
        let name = cells[1].trim();
        if !is_nacho_resource(name) {
            continue;
        }
        let live_instances = cells[3].trim().parse::<u32>().unwrap_or(0);
        rows.push(ContainerAppRow {
            id: cells[0].trim().to_owned(),
            name: name.to_owned(),
            state: cells[2].trim().to_owned(),
            live_instances,
        });
    }
    rows
}

pub(crate) fn parse_container_instances(output: &str) -> Vec<SandboxInstanceRow> {
    let mut rows = Vec::new();
    for cells in parse_table_rows(output) {
        if cells.len() < 4 || cells[0].eq_ignore_ascii_case("INSTANCE") {
            continue;
        }
        let name = cells[1].trim();
        if name.is_empty() || name == "-" {
            continue;
        }
        rows.push(SandboxInstanceRow {
            name: name.to_owned(),
            state: cells[2].trim().to_owned(),
            location: cells[3].trim().to_owned(),
        });
    }
    rows
}

fn parse_table_rows(output: &str) -> Vec<Vec<&str>> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let inner = trimmed.strip_prefix('│')?.strip_suffix('│')?;
            let cells: Vec<&str> = inner.split('│').map(str::trim).collect();
            (!cells.is_empty() && !cells[0].starts_with('─')).then_some(cells)
        })
        .collect()
}

fn worker_outdated(config: &CloudflareConfig) -> bool {
    config.worker_api < crate::provision::REQUIRED_WORKER_API
}

fn update_button_label(outdated: bool) -> &'static str {
    if outdated {
        "Update worker"
    } else {
        "Redeploy"
    }
}

fn core_resources(config: &CloudflareConfig) -> Vec<RuntimeDeployedResource> {
    let has_token = config
        .api_token
        .as_deref()
        .is_some_and(|tok| !tok.trim().is_empty());
    let outdated = worker_outdated(config);
    vec![
        RuntimeDeployedResource {
            kind: "Worker".to_owned(),
            name: NACHO_PREFIX.to_owned(),
            status: if outdated { "update available" } else { "deployed" }.to_owned(),
            detail: Some(if outdated {
                format!("{} · newer Nacho runtime available", config.worker_url)
            } else {
                config.worker_url.clone()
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
        RuntimeDeployedResource {
            kind: "Secret".to_owned(),
            name: "NACHO_API_TOKEN".to_owned(),
            status: if has_token { "configured" } else { "missing" }.to_owned(),
            detail: Some("256-bit private Bearer authentication".to_owned()),
            tone: if has_token { "success" } else { "warning" }.to_owned(),
        },
    ]
}

fn container_app_resource(
    app: &ContainerAppRow,
    info: Option<&ContainerInfoJson>,
    active: u32,
    standby: u32,
) -> RuntimeDeployedResource {
    let detail = match info {
        Some(meta) if meta.configuration.vcpu > 0 => Some(format!(
            "{} vCPU · {} · {} disk · v{} · max {}",
            meta.configuration.vcpu,
            meta.configuration.memory,
            meta.configuration.disk.size,
            meta.version,
            meta.max_instances
        )),
        _ => Some(format!("state: {}", app.state)),
    };
    RuntimeDeployedResource {
        kind: "Container App".to_owned(),
        name: app.name.clone(),
        status: format!("{active} active · {standby} standby"),
        detail,
        tone: if active > 0 { "success" } else { "muted" }.to_owned(),
    }
}

fn append_sandbox_rows(
    out: &mut Vec<RuntimeDeployedResource>,
    instances: &[SandboxInstanceRow],
) {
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
            status: if active { row.state } else { "sleeping".to_owned() },
            detail: loc,
            tone: if active { "success" } else { "muted" }.to_owned(),
        });
    }
}

fn active_count(
    info: Option<&ContainerInfoJson>,
    instances: &[SandboxInstanceRow],
    fallback: u32,
) -> u32 {
    let from_instances = instances
        .iter()
        .filter(|row| is_active_state(&row.state))
        .count() as u32;
    let from_info = info.map_or(0, |meta| {
        meta.health
            .instances
            .active
            .max(meta.health.instances.assigned)
            .max(meta.health.instances.starting)
    });
    from_instances.max(from_info).max(fallback)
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

async fn list_nacho_containers<H: Host>(host: &H) -> Vec<ContainerAppRow> {
    let Some(output) = run_wrangler(host, "containers list").await else {
        return Vec::new();
    };
    parse_containers_list(&output)
}

async fn fetch_nacho_r2_bucket<H: Host>(host: &H) -> Option<RuntimeDeployedResource> {
    let cmd = crate::provision::cf_or_wrangler_command("r2 buckets list", "r2 bucket list");
    let output = run_shell_stdout(host, cmd).await?;
    let present = parse_r2_bucket_present(&output, R2_BUCKET);
    present.then(|| RuntimeDeployedResource {
        kind: "R2 Bucket".to_owned(),
        name: R2_BUCKET.to_owned(),
        status: "active · 7d/14d TTL".to_owned(),
        detail: Some("/persist (7d expiry) & shared Cargo cache (14d expiry)".to_owned()),
        tone: "success".to_owned(),
    })
}

fn parse_r2_bucket_present(output: &str, name: &str) -> bool {
    if let Some(raw) = extract_json_object(output)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw)
        && let Some(arr) = val.get("buckets").and_then(serde_json::Value::as_array)
    {
        return arr
            .iter()
            .any(|b| b.get("name").and_then(serde_json::Value::as_str) == Some(name));
    }
    output.lines().any(|line| {
        line.trim()
            .strip_prefix("name:")
            .is_some_and(|val| val.trim() == name)
    })
}

async fn container_info<H: Host>(host: &H, id: &str) -> Option<ContainerInfoJson> {
    if !is_safe_id(id) {
        return None;
    }
    let output = run_wrangler(host, &format!("containers info {id}")).await?;
    extract_json_object(&output).and_then(|raw| serde_json::from_str(raw).ok())
}

async fn list_container_instances<H: Host>(host: &H, id: &str) -> Vec<SandboxInstanceRow> {
    if !is_safe_id(id) {
        return Vec::new();
    }
    let Some(output) = run_wrangler(host, &format!("containers instances {id}")).await else {
        return Vec::new();
    };
    parse_container_instances(&output)
}

fn extract_json_object(raw: &str) -> Option<&str> {
    let start = raw.find('{')?;
    let end = raw.rfind('}')?;
    (end > start).then(|| &raw[start..=end])
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
}

async fn run_shell_stdout<H: Host>(host: &H, command: String) -> Option<String> {
    let req = ShellRunReq {
        cwd: ".".to_owned(),
        command,
        timeout_ms: Some(WRANGLER_TIMEOUT_MS),
        session_id: None,
        stdin: None,
    };
    let res: ShellRunRes = call_json(host, services::SHELL_LOCAL, "run", &req)
        .await
        .ok()?;
    (res.exit_code == 0).then_some(res.stdout)
}

async fn run_wrangler<H: Host>(host: &H, subcommand: &str) -> Option<String> {
    let cmd = crate::provision::wrangler_shell_command(subcommand, false);
    run_shell_stdout(host, cmd).await
}
