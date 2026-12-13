mod components;
mod plugins;
use crate::{
    api,
    host::{Host, HostError},
    inventory,
    state::{self, UpdaterState},
};
use nacho_contracts::topics;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(PartialEq)]
pub(crate) enum Mode {
    Startup,
    Automatic,
    Check,
    Retry,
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
                "Failed: {}. Retry in Settings → Updates.",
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

pub(crate) async fn run<H: Host>(host: &H, mode: Mode) -> Result<Value, HostError> {
    let initial = state::load(host).await?;
    if mode != Mode::Check && !initial.auto_update {
        return Ok(Value::Null);
    }
    if matches!(mode, Mode::Automatic | Mode::Startup) && inventory::busy(host).await {
        crate::schedule::postpone(host).await;
        return Ok(Value::Null);
    }
    let guard = match host.live().start() {
        Ok(guard) => guard,
        Err(_) if mode == Mode::Retry => {
            crate::schedule::retry(host, 2_000).await;
            return Ok(Value::Null);
        }
        Err(err) => return Err(err),
    };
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
    let outcome = execute(host, &initial, &mut pass).await;
    drop(guard);
    api::emit_updated(host).await;
    outcome
}

async fn execute<H: Host>(
    host: &H,
    initial: &UpdaterState,
    pass: &mut Pass,
) -> Result<Value, HostError> {
    if !matches!(pass.mode, Mode::Components(..)) {
        api::emit_updated(host).await;
        plugins::sync(host, pass).await?;
    }
    components::reconcile(host, pass).await?;
    if let Mode::Components(count, _) = pass.mode {
        let summary = pass.report.summary(count);
        notify(host, &summary, false).await;
        return Ok(Value::String(summary));
    }
    if pass.mode == Mode::Retry {
        return Ok(Value::Null);
    }
    let env = state::fetch_env(host).await;
    let check = if env
        .as_ref()
        .is_some_and(|e| e.self_update_supported || pass.mode == Mode::Check)
    {
        api::check_desktop(host, initial).await
    } else {
        Ok(())
    };
    let st = state::change(host, |st| {
        st.last_checked = Some(state::now());
    })
    .await?;
    if pass.mode == Mode::Check {
        check?;
    }
    crate::host::encode(&st)
}

async fn notify<H: Host>(host: &H, message: &str, running: bool) {
    let event = json!({"kind":"updates","notice":{"message":message,"running":running}});
    let _ = host.emit(topics::UPDATES_CHANGED, event.clone()).await;
    let _ = host.emit(topics::UI_UPDATED, event).await;
}

async fn progress<H: Host>(host: &H, message: String, active: BTreeSet<String>) {
    {
        let mut v = host.live().view();
        v.progress = Some(message.clone());
        v.active = active;
    }
    notify(host, &message, true).await;
}

pub(crate) async fn update_plugin<H: Host>(host: &H, payload: &Value) -> Result<Value, HostError> {
    let guard = host.live().start()?;
    let id = payload["id"].as_str().unwrap_or_default();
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
    drop(guard);
    api::emit_updated(host).await;
    result
}
