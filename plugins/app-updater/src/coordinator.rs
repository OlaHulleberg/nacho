mod components;
mod plugins;
mod queue;
use crate::{
    api,
    host::{Host, HostError, call_json, decode, encode},
    inventory, managed,
    state::{self, UpdaterState},
};
use nacho_contracts::app_update::CheckUpdateRes;
use nacho_contracts::protocol::ParallelCall;
use nacho_contracts::{services, topics};
pub(crate) use queue::{drain, enqueue, run};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Mode {
    Startup,
    Automatic,
    ReconcileComponents,
    Check,
    Plugin(String),
    Install(String),
    Retry,
    RetryRuntime(String),
    ApplyComponent(String),
    Components(usize, Option<String>),
}

#[derive(Default)]
struct Report {
    updated: Vec<String>,
    deferred: Vec<String>,
    failed: Vec<String>,
}

impl Report {
    fn summary(&self, count: usize) -> String {
        let mut parts = vec![format!(
            "Updated {count} plugin{}",
            if count == 1 { "" } else { "s" }
        )];
        if !self.updated.is_empty() {
            parts.push(format!("Updated {}", self.updated.join(", ")));
        }
        if !self.deferred.is_empty() {
            parts.push(format!("Deferred while busy: {}", self.deferred.join(", ")));
        }
        if !self.failed.is_empty() {
            parts.push(format!(
                "Failed: {}. Retry in Settings → Updates & Advanced.",
                self.failed.join(" · ")
            ));
        }
        parts.join(" · ")
    }
}

struct Pass {
    mode: Mode,
    retry: BTreeSet<String>,
    report: Report,
}

impl Pass {
    fn selects(&self, key: &str) -> bool {
        self.mode != Mode::Retry || self.retry.contains(key)
    }
}

async fn execute<H: Host>(host: &H, mode: Mode) -> Result<Value, HostError> {
    match mode {
        Mode::Plugin(id) => return update_plugin(host, &id).await,
        Mode::Install(version) => return api::install(host, &version).await,
        _ => {}
    }
    let initial = state::load(host).await?;
    if matches!(mode, Mode::Automatic | Mode::Startup) && inventory::busy(host).await {
        crate::schedule::postpone(host).await;
        return Ok(Value::Null);
    }
    let retry = if matches!(mode, Mode::Startup | Mode::Automatic | Mode::Retry) {
        std::mem::take(&mut host.live().view().deferred)
    } else {
        BTreeSet::new()
    };
    if mode == Mode::Retry && retry.is_empty() {
        return Ok(Value::Null);
    }
    let mut pass = Pass {
        mode,
        retry,
        report: Report::default(),
    };
    dispatch_pass(host, &initial, &mut pass).await
}

async fn dispatch_pass<H: Host>(
    host: &H,
    initial: &UpdaterState,
    pass: &mut Pass,
) -> Result<Value, HostError> {
    match &pass.mode {
        Mode::Check => execute_check(host, initial, pass).await,
        Mode::RetryRuntime(key) => components::retry_runtime(host, key, &mut pass.report).await,
        Mode::ApplyComponent(key) => components::apply_component(host, key, &mut pass.report).await,
        _ => execute_scheduled(host, initial, pass).await,
    }
}

async fn run_desktop_check<H: Host>(
    host: &H,
    initial: &UpdaterState,
    mode: &Mode,
) -> Result<(), HostError> {
    host.live().view().reset_app_feedback();
    api::emit_updated(host).await;
    let _ = check_desktop(host, initial, mode).await;
    state::change(host, |st| st.last_checked = Some(state::now())).await?;
    api::emit_updated(host).await;
    Ok(())
}

async fn execute_scheduled<H: Host>(
    host: &H,
    initial: &UpdaterState,
    pass: &mut Pass,
) -> Result<Value, HostError> {
    let scheduled = matches!(pass.mode, Mode::Startup | Mode::Automatic);
    if scheduled && initial.auto_update {
        run_desktop_check(host, initial, &pass.mode).await?;
    }
    if (scheduled || pass.mode == Mode::Retry) && initial.auto_update {
        plugins::sync(host, pass).await?;
    }
    if scheduled {
        enqueue(host, Mode::ReconcileComponents).await?;
        return encode(&state::load(host).await?);
    }
    components::reconcile(host, pass).await?;
    match pass.mode {
        Mode::Components(count, _) => {
            let summary = pass.report.summary(count);
            notify(host, &summary, false).await;
            Ok(Value::String(summary))
        }
        Mode::Retry | Mode::ReconcileComponents => Ok(Value::Null),
        _ => encode(&state::load(host).await?),
    }
}

async fn execute_check<H: Host>(
    host: &H,
    initial: &UpdaterState,
    pass: &mut Pass,
) -> Result<Value, HostError> {
    host.live().view().reset_app_feedback();
    api::emit_updated(host).await;
    let include_desktop = state::fetch_env(host).await.is_some();
    let entries = managed::list(host, true, None).await;
    let groups = managed::check_groups(&entries);
    if !groups.is_empty() {
        progress(host, "Checking managed components…".into(), BTreeSet::new()).await;
    }
    let desktop = run_parallel_check(host, initial, include_desktop, &groups).await?;
    components::apply_available(host, pass).await?;
    state::change(host, |st| st.last_checked = Some(state::now())).await?;
    desktop?;
    encode(&state::load(host).await?)
}

async fn run_parallel_check<H: Host>(
    host: &H,
    initial: &UpdaterState,
    include_desktop: bool,
    groups: &[(String, Vec<&managed::Entry>)],
) -> Result<Result<(), HostError>, HostError> {
    let mut calls = Vec::with_capacity(groups.len() + 2);
    let desktop_idx = if include_desktop {
        let idx = calls.len();
        calls.push(ParallelCall {
            service: services::APP_UPDATE.to_owned(),
            method: "check_update".to_owned(),
            input: encode(&api::desktop_check_req(initial, false))?,
        });
        Some(idx)
    } else {
        None
    };
    calls.push(ParallelCall {
        service: services::PLUGIN_REPOS.to_owned(),
        method: "refresh_inventory".to_owned(),
        input: json!({}),
    });
    let providers_offset = calls.len();
    for (service, items) in groups {
        calls.push(managed::batch_check_call(service, items)?);
    }
    let batch: Result<Vec<Result<Value, String>>, HostError> =
        call_json(host, services::KERNEL_CONTROL, "call_parallel", &calls).await;
    let results = match batch {
        Ok(results) => results,
        Err(error) => {
            return Ok(
                fallback_check(host, initial, include_desktop, !groups.is_empty(), &error).await,
            );
        }
    };
    let desktop = match desktop_idx {
        Some(idx) => {
            let parsed = decode_desktop_result(results.get(idx));
            api::apply_desktop_check(host, initial, parsed).await
        }
        None => Ok(()),
    };
    let provider_results = results.get(providers_offset..).unwrap_or_default();
    let fallback = managed::apply_batch_results(host, groups, provider_results);
    managed::run_fallback_checks(host, &fallback).await;
    Ok(desktop)
}

async fn fallback_check<H: Host>(
    host: &H,
    initial: &UpdaterState,
    include_desktop: bool,
    has_components: bool,
    error: &HostError,
) -> Result<(), HostError> {
    let desktop = if include_desktop {
        api::check_desktop(host, initial, false).await
    } else {
        Ok(())
    };
    let _ = inventory::catalog(host, true).await;
    if has_components {
        let message = if error.code == "unknown_method" {
            "Update the desktop app to check managed components together."
        } else {
            "Could not check managed components. Try again."
        };
        notify(host, message, false).await;
    }
    desktop
}

fn decode_desktop_result(
    slot: Option<&Result<Value, String>>,
) -> Result<CheckUpdateRes, HostError> {
    match slot {
        Some(Ok(value)) => decode(value.clone()),
        Some(Err(message)) => Err(HostError::new("check_update", message.clone())),
        None => Err(HostError::new("check_update", "Check failed. Try again.")),
    }
}

async fn check_desktop<H: Host>(
    host: &H,
    initial: &UpdaterState,
    mode: &Mode,
) -> Result<(), HostError> {
    if !state::fetch_env(host)
        .await
        .is_some_and(|env| *mode == Mode::Check || env.self_update_supported)
    {
        return Ok(());
    }
    api::check_desktop(
        host,
        initial,
        matches!(mode, Mode::Startup | Mode::Automatic | Mode::Retry),
    )
    .await
}

async fn notify<H: Host>(host: &H, message: &str, running: bool) {
    let event = json!({"kind":"updates","notice":{"message":message,"running":running}});
    let _ = host.emit(topics::UPDATES_CHANGED, event).await;
    api::emit_updated(host).await;
}

async fn progress<H: Host>(host: &H, message: String, active: BTreeSet<String>) {
    {
        let mut v = host.live().view();
        v.progress = Some(message.clone());
        v.active = active;
    }
    notify(host, &message, true).await;
}

async fn update_plugin<H: Host>(host: &H, id: &str) -> Result<Value, HostError> {
    let data = inventory::catalog(host, false).await?;
    let Some(item) = data
        .catalog
        .iter()
        .find(|i| i.id == id && i.status == "update_available")
    else {
        return Err(HostError::new("stale", "Check for updates again."));
    };
    progress(
        host,
        format!("Updating {}…", item.label()),
        BTreeSet::from([item.key()]),
    )
    .await;
    let result = host
        .call(
            nacho_contracts::services::PLUGIN_REPOS,
            "update_plugin",
            json!({"plugin_id":id,"skip_reconcile":true}),
        )
        .await;
    if result.is_err() {
        host.live().view().failed.insert(item.key());
    } else {
        host.live().view().clear(&item.key());
        if state::load(host).await.is_ok_and(|st| st.auto_update) {
            let mut pass = Pass {
                mode: Mode::Components(1, Some(id.to_owned())),
                retry: BTreeSet::new(),
                report: Report::default(),
            };
            let _ = components::reconcile(host, &mut pass).await;
        }
    }
    result.map(|_| Value::Null)
}
