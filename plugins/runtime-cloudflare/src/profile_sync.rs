mod collections;
pub(crate) mod outputs;
mod plugins;
mod projects;
mod replay;
mod threads;
mod timers;
mod watch;
pub(crate) mod window;

use crate::{
    account,
    api::{self, CloudflareConfig},
    host::{Host, HostError, call_json, decode},
    manifest::{NAMESPACE, RUNTIME_ID},
    release, store,
};
use nacho_contracts::session::SessionMeta;
use nacho_contracts::{services, topics};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
pub(crate) use timers::{TOPICS, cancel, event, schedule_pull, watch_topic};
pub(crate) use watch::{adopt_orphaned, busy, connect};

#[cfg(feature = "native")]
pub(crate) use timers::{RECONCILE, serialized};

type Rows = BTreeMap<String, Value>;

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Baseline {
    device_id: Option<String>,
    hydrated: bool,
    last_pull_rev: u64,
    hashes: BTreeMap<String, String>,
    aliases: BTreeMap<String, String>,
    replay: BTreeMap<String, (u64, u64)>,
    source: String,
    pending: Rows,
    plugin_config: Rows,
    managed_plugins: std::collections::BTreeSet<String>,
    summary: Value,
}

pub(crate) async fn root_session_id(host: &impl Host, id: &str) -> Result<String, HostError> {
    let mut current = id.trim().to_owned();
    if current.is_empty() {
        return Ok(current);
    }
    for _ in 0..16 {
        let Some(meta) = store::get::<SessionMeta, _>(host, "sessions", &current).await? else {
            break;
        };
        if !meta.is_subagent() {
            break;
        }
        let Some(parent) = meta.parent_session_id else {
            break;
        };
        let parent = parent.trim().to_owned();
        if parent.is_empty() || parent == current {
            break;
        }
        current = parent;
    }
    Ok(current)
}

pub(super) fn root_in_map(sessions: &Rows, id: &str) -> String {
    let mut current = id.trim().to_owned();
    for _ in 0..16 {
        let Some(value) = sessions.get(&current) else {
            break;
        };
        let Ok(meta) = decode::<SessionMeta>(value.clone()) else {
            break;
        };
        if !meta.is_subagent() {
            break;
        }
        let Some(parent) = meta.parent_session_id else {
            break;
        };
        let parent = parent.trim().to_owned();
        if parent.is_empty() || parent == current {
            break;
        }
        current = parent;
    }
    current
}

fn invalid() -> HostError {
    HostError::new("cloudflare_sync", "Invalid sync response.")
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str, HostError> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(invalid)
}

fn parse(v: &Value) -> Result<Value, HostError> {
    if v.is_null() {
        return Ok(Value::Null);
    }
    serde_json::from_str(v.as_str().ok_or_else(invalid)?).map_err(|_| invalid())
}

fn hash(key: &str, v: &Value) -> String {
    let mut canonical = v.clone();
    if key.starts_with("thread:")
        && let Some(row) = canonical.as_object_mut()
    {
        for key in ["updated_at_ms", "rev", "last_seq"] {
            row.remove(key);
        }
    }
    canonical.sort_all_objects();
    hex_lower(Sha256::digest(canonical.to_string()))
}

impl Baseline {
    fn track(&mut self, key: &str, value: &Value) {
        if key == "plugins:plugin_repos.installed" {
            self.managed_plugins = value
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys().cloned())
                .collect();
        }
        if value.is_null() {
            self.hashes.remove(key);
        } else {
            self.hashes.insert(key.into(), hash(key, value));
        }
    }
}

fn state_key(c: &CloudflareConfig) -> Result<String, HostError> {
    let id = c
        .deployment_id
        .as_ref()
        .or(c.account_id.as_ref())
        .ok_or_else(invalid)?;
    Ok(format!("sync_baseline:{id}"))
}

pub(crate) async fn summary(host: &impl Host, c: &CloudflareConfig) -> Result<Value, HostError> {
    Ok(store::get::<Baseline, _>(host, NAMESPACE, &state_key(c)?)
        .await?
        .unwrap_or_default()
        .summary)
}

async fn snapshot(host: &impl Host, state: &Baseline) -> Result<Rows, HostError> {
    let mut rows = collections::snapshot(host, state).await?;
    threads::snapshot(host, state, &mut rows).await?;
    Ok(rows)
}

async fn apply_config(
    host: &impl Host,
    state: &mut Baseline,
    changes: &Value,
) -> Result<(), HostError> {
    let mut touched = Vec::new();
    let mut items = changes["config_items"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .collect::<Vec<_>>();
    items.sort_by_key(|v| {
        !v["item_key"]
            .as_str()
            .is_some_and(|s| s.starts_with("project:"))
    });
    for item in items {
        let id = format!(
            "{}:{}",
            field(item, "collection")?,
            field(item, "item_key")?
        );
        let v = parse(item.get("value_json").ok_or_else(invalid)?)?;
        if state.hydrated && state.hashes.get(&id) == Some(&hash(&id, &v)) {
            continue;
        }
        if id.starts_with("plugins:") {
            state.plugin_config.insert(id, v);
            continue;
        }
        collections::apply(host, state, &id, v).await?;
        touched.push(id);
    }
    track_applied(host, state, touched).await
}

async fn track_applied(
    host: &impl Host,
    state: &mut Baseline,
    touched: Vec<String>,
) -> Result<(), HostError> {
    if !touched.is_empty() {
        let applied = collections::snapshot(host, state).await?;
        for id in touched {
            state.track(&id, applied.get(&id).unwrap_or(&Value::Null));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncMode {
    Manual,
    Foreground,
    Background,
    PushOnly,
}

async fn apply_plugin_metadata(host: &impl Host, state: &mut Baseline) -> Result<(), HostError> {
    let mut touched = Vec::new();
    for (id, value) in std::mem::take(&mut state.plugin_config) {
        collections::apply(host, state, &id, value).await?;
        touched.push(id);
    }
    track_applied(host, state, touched).await
}

async fn reconcile_plugins(host: &impl Host, state: &mut Baseline) -> Result<(), HostError> {
    apply_plugin_metadata(host, state).await?;
    if !state.pending.is_empty() {
        plugins::reconcile(host, state).await?;
        track_applied(host, state, vec!["plugins:plugin_repos.installed".into()]).await?;
    }
    Ok(())
}

async fn baseline(host: &impl Host, c: &CloudflareConfig) -> Result<Baseline, HostError> {
    let mut state = store::get::<Baseline, _>(host, NAMESPACE, &state_key(c)?)
        .await?
        .unwrap_or_default();
    if c.device_id != state.device_id {
        state.hydrated = false;
        state.last_pull_rev = 0;
        state.device_id.clone_from(&c.device_id);
    }
    Ok(state)
}

async fn emit_pull(host: &impl Host) -> Result<(), HostError> {
    host.emit(
        topics::UI_UPDATED,
        json!({"kind":"sync_pull","id":RUNTIME_ID}),
    )
    .await
}

async fn apply_changes(
    host: &impl Host,
    state: &mut Baseline,
    changes: &Value,
    config_items: &[Value],
    threads: &[Value],
) -> Result<bool, HostError> {
    let has_delta = !state.hydrated || !config_items.is_empty() || !threads.is_empty();
    if has_delta {
        let mut local = collections::snapshot(host, state).await?;
        let lookup = if !state.hydrated || !threads.is_empty() {
            Some(threads::snapshot_with_lookup(host, state, &mut local).await?)
        } else {
            None
        };
        if !config_items.is_empty() {
            apply_config(host, state, changes).await?;
        }
        if let Some(lookup) = lookup.as_ref() {
            for row in threads {
                threads::apply(host, state, row.clone(), &local, lookup).await?;
            }
        }
    }
    let active_changed = watch::apply_active(host, &changes["active_sessions"]).await?;
    Ok(has_delta || active_changed)
}

async fn pull(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
    mode: SyncMode,
) -> Result<Value, HostError> {
    let after = if state.hydrated {
        state.last_pull_rev
    } else {
        0
    };
    let changes =
        account::request(host, c, &format!("/sync/changes?after_rev={after}"), None).await?;
    let rev = changes["rev"]
        .as_u64()
        .filter(|rev| *rev >= after)
        .ok_or_else(invalid)?;
    let config_items = changes["config_items"].as_array().ok_or_else(invalid)?;
    let threads = changes["threads"].as_array().ok_or_else(invalid)?;
    let applied = apply_changes(host, state, &changes, config_items, threads).await?;
    let rev_changed = !state.hydrated || rev != state.last_pull_rev;
    state.hydrated = true;
    state.last_pull_rev = rev;
    let summary_changed = changes.get("summary").is_some_and(|v| *v != state.summary);
    if summary_changed {
        state.summary = changes["summary"].clone();
    }
    apply_plugin_metadata(host, state).await?;
    if applied || rev_changed || summary_changed {
        store::put(host, NAMESPACE, &state_key(c)?, state).await?;
        let selection = if host.independent_selection() && !threads.is_empty() {
            let studio = store::get::<Value, _>(host, "ui_state", "studio")
                .await?
                .unwrap_or_default();
            studio["selected_session_id"].as_str().is_some_and(|id| {
                state.replay.contains_key(id) && threads.iter().any(|t| t["session_id"] == id)
            })
        } else {
            false
        };
        host.emit(
            topics::UI_UPDATED,
            json!({"kind":"sync_pull","id":RUNTIME_ID,"selection":selection}),
        )
        .await?;
    }
    watch::reconcile(host, c).await?;
    if summary_changed {
        account::emit_pool_updated(host).await?;
    }
    finish_pull(host, c, state, mode).await?;
    Ok(state.summary.clone())
}

async fn finish_pull(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
    mode: SyncMode,
) -> Result<(), HostError> {
    if state.replay.is_empty() && state.pending.is_empty() {
        return Ok(());
    }
    replay::pending(host, c, state, mode == SyncMode::Manual).await?;
    if !state.pending.is_empty() {
        if mode == SyncMode::Background && !host.independent_selection() {
            reconcile_plugins(host, state).await?;
        } else {
            timers::schedule_reconcile(host, c).await;
        }
    }
    store::put(host, NAMESPACE, &state_key(c)?, state).await
}

fn wire(key: &str, value: &Value, known: bool) -> Result<Value, HostError> {
    let (collection, id) = key.split_once(':').ok_or_else(invalid)?;
    if collection == "thread" {
        if value.is_null() {
            return Ok(threads::deletion(id));
        }
        let mut row = value.clone();
        if known {
            row["updated_at_ms"] = json!(release::now_ms());
        }
        return Ok(row);
    }
    Ok(
        json!({"collection":collection,"item_key":id,"updated_at_ms":release::now_ms(),
        "value_json":(!value.is_null()).then(||value.to_string())}),
    )
}

fn delta(state: &Baseline, mut rows: Rows) -> Rows {
    for key in state.hashes.keys() {
        rows.entry(key.clone()).or_default();
    }
    rows.retain(|key, v| state.hashes.get(key) != Some(&hash(key, v)));
    rows
}

fn advance_push_rev(state: &mut Baseline, response: &Value, batch_len: u64) {
    let Some(rev) = response["rev"].as_u64() else {
        return;
    };
    let Some(config) = response["applied_config"].as_u64() else {
        return;
    };
    let Some(threads) = response["applied_threads"].as_u64() else {
        return;
    };
    if threads > 0 && response.get("thread_heads").is_none() {
        return;
    }
    let Some(applied) = config.checked_add(threads) else {
        return;
    };
    if state.hydrated
        && applied == batch_len
        && state.last_pull_rev.checked_add(applied) == Some(rev)
    {
        state.last_pull_rev = rev;
    }
}

async fn apply_pushed_heads(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
    response: &Value,
) -> Result<bool, HostError> {
    let Some(heads) = response["thread_heads"].as_array() else {
        return Ok(false);
    };
    let mut queued = false;
    for entry in heads {
        let Some(id) = entry["session_id"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(last) = entry["last_seq"].as_u64().filter(|n| *n > 0) else {
            continue;
        };
        let updated = entry["updated_at_ms"].as_u64().unwrap_or_default();
        let root = root_session_id(host, id).await?;
        let current = replay::cursor(host, &c.worker_url, &root, id)
            .await?
            .unwrap_or_default();
        if last > current {
            state.replay.insert(id.to_owned(), (updated, last));
            queued = true;
        }
        window::update(host, id, Some(last), None, None).await?;
    }
    Ok(queued)
}

async fn push(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
) -> Result<usize, HostError> {
    let snapshot = snapshot(host, state).await?;
    let bytes: usize = snapshot
        .iter()
        .filter(|(key, _)| !key.starts_with("thread:"))
        .map(|(key, v)| key.len() + v.to_string().len())
        .sum();
    if bytes >= 50_000 {
        return Err(HostError::new(
            "profile_size",
            "Portable settings exceed the 50 KB sync limit.",
        ));
    }
    let mut rows = delta(state, snapshot);
    let count = rows.len();
    while !rows.is_empty() {
        let mut data = json!({"config_items":[],"threads":[]});
        let mut batch = Rows::new();
        let mut bytes = 64;
        while let Some((key, value)) = rows.first_key_value() {
            let row = wire(key, value, state.hashes.contains_key(key))?;
            bytes += row.to_string().len() + 1;
            if batch.len() == 256 || bytes > 1_048_576 {
                break;
            }
            let group = if key.starts_with("thread:") {
                "threads"
            } else {
                "config_items"
            };
            data[group].as_array_mut().ok_or_else(invalid)?.push(row);
            let (key, value) = rows.pop_first().ok_or_else(invalid)?;
            batch.insert(key, value);
        }
        if batch.is_empty() {
            return Err(invalid());
        }
        let batch_len = batch.len() as u64;
        let response = account::request(host, c, "/sync/push", Some(data)).await?;
        let queued = apply_pushed_heads(host, c, state, &response).await?;
        advance_push_rev(state, &response, batch_len);
        for (key, value) in batch {
            state.track(&key, &value);
        }
        store::put(host, NAMESPACE, &state_key(c)?, state).await?;
        if queued {
            replay::pending(host, c, state, false).await?;
            store::put(host, NAMESPACE, &state_key(c)?, state).await?;
        }
    }
    Ok(count)
}

pub(crate) async fn sync_now(host: &impl Host, c: &CloudflareConfig) -> Result<Value, HostError> {
    sync(host, c, SyncMode::Manual).await
}

pub(crate) async fn run(host: &impl Host, c: &CloudflareConfig) -> Result<Value, HostError> {
    sync(host, c, SyncMode::Foreground).await
}

async fn run_background(host: &impl Host, c: &CloudflareConfig) -> Result<Value, HostError> {
    sync(host, c, SyncMode::Background).await
}

async fn reconcile_background(host: &impl Host, c: &CloudflareConfig) -> Result<(), HostError> {
    let key = state_key(c)?;
    let mut state = baseline(host, c).await?;
    if state.plugin_config.is_empty() && state.pending.is_empty() {
        return Ok(());
    }
    reconcile_plugins(host, &mut state).await?;
    store::put(host, NAMESPACE, &key, &state).await
}

async fn prepare_push(
    host: &impl Host,
    c: &CloudflareConfig,
    state: &mut Baseline,
    key: &str,
) -> Result<Value, HostError> {
    replay::pending(host, c, state, false).await?;
    if !state.plugin_config.is_empty() {
        apply_plugin_metadata(host, state).await?;
    }
    if !state.pending.is_empty() {
        timers::schedule_reconcile(host, c).await;
    }
    store::put(host, NAMESPACE, key, state).await?;
    Ok(state.summary.clone())
}

async fn sync(host: &impl Host, c: &CloudflareConfig, mode: SyncMode) -> Result<Value, HostError> {
    let key = state_key(c)?;
    let mut state = baseline(host, c).await?;
    replay::migrate(host, &mut state, c).await?;
    let mut summary = if mode != SyncMode::PushOnly || !state.hydrated {
        pull(host, c, &mut state, mode).await?
    } else {
        prepare_push(host, c, &mut state, &key).await?
    };
    let _ = outputs::flush(host, c).await;
    let count = match push(host, c, &mut state).await {
        Err(err) if err.code == "hydrate_required" => {
            state.hydrated = false;
            summary = pull(host, c, &mut state, mode).await?;
            push(host, c, &mut state).await?
        }
        other => other?,
    };
    if mode == SyncMode::Manual {
        let _ = replay::probe_selected(host, c, true).await;
    }
    Ok(
        json!({"ok":true,"last_pull_rev":state.last_pull_rev,"hydrated":true,"pushed":count,"summary":summary}),
    )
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
