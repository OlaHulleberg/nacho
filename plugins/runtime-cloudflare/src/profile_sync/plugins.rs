use super::*;
use collections::{select, write};

pub(super) fn references(v: &Value) -> Value {
    let mut result = json!({});
    if let Some(records) = v.as_object() {
        for (id, record) in records {
            result[id] = select(
                record,
                &[
                    "plugin_id",
                    "repo_id",
                    "version",
                    "repo_public_key",
                    "sha256",
                ],
            );
        }
    }
    result
}

pub(super) fn sources(v: &Value) -> Value {
    let rows = v
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let mut source = select(
                row,
                &[
                    "id",
                    "name",
                    "owner",
                    "description",
                    "url",
                    "enabled",
                    "public_key",
                    "fingerprint",
                    "auth",
                ],
            );
            source["auth_state"] = json!({"state":"none"});
            source["plugin_count"] = json!(0);
            source
        })
        .collect();
    Value::Array(rows)
}

async fn disabled(host: &impl Host, value: &Value) -> Result<(), HostError> {
    let old = store::get::<Vec<String>, _>(host, "kernel", "disabled_plugins")
        .await?
        .unwrap_or_default();
    let next = if value.is_null() {
        Vec::new()
    } else {
        decode(value.clone())?
    };
    for (ids, other, method) in [
        (&old, &next, "enable_plugin"),
        (&next, &old, "disable_plugin"),
    ] {
        for id in ids.iter().filter(|id| !other.contains(id)) {
            let _ = host
                .call(services::KERNEL_CONTROL, method, json!({"plugin_id":id}))
                .await;
        }
    }
    write(host, "kernel", "disabled_plugins", value).await
}

pub(super) async fn apply(
    host: &impl Host,
    state: &mut Baseline,
    key: &str,
    value: Value,
) -> Result<(), HostError> {
    match key {
        "disabled_plugins" => disabled(host, &value).await,
        "installed" => {
            state.pending = if value.is_null() {
                Rows::new()
            } else {
                decode(value)?
            };
            for id in &state.managed_plugins {
                state.pending.entry(id.clone()).or_default();
            }
            Ok(())
        }
        _ => write(host, "plugin_repos", "sources", &value).await,
    }
}

fn already_satisfied(installed: &Value, desired: &Value) -> bool {
    if desired.is_null() {
        return installed.is_null();
    }
    if installed == desired {
        return true;
    }
    let (Some(inst_ver), Some(want_ver)) = (
        installed["version"].as_str().and_then(|v| semver::Version::parse(v).ok()),
        desired["version"].as_str().and_then(|v| semver::Version::parse(v).ok()),
    ) else {
        return false;
    };
    let same_repo = installed["repo_id"].as_str() == desired["repo_id"].as_str();
    let inst_key = installed["repo_public_key"].as_str().unwrap_or_default();
    let want_key = desired["repo_public_key"].as_str().unwrap_or_default();
    let same_key = inst_key.is_empty()
        || want_key.is_empty()
        || inst_key.eq_ignore_ascii_case(want_key);
    same_repo && same_key && inst_ver >= want_ver
}

async fn plugin_repos_busy(host: &impl Host) -> bool {
    let Ok(ops) = host
        .call(services::PLUGIN_REPOS, "operations", Value::Null)
        .await
    else {
        return false;
    };
    ["syncing", "updating"]
        .iter()
        .any(|field| ops[field].as_array().is_some_and(|items| !items.is_empty()))
}

pub(super) async fn reconcile(host: &impl Host, state: &mut Baseline) -> Result<(), HostError> {
    if state.pending.is_empty() {
        return Ok(());
    }
    let installed = store::get::<Value, _>(host, "plugin_repos", "installed")
        .await?
        .unwrap_or_default();
    state
        .pending
        .retain(|id, record| !already_satisfied(&installed[id], record));
    if state.pending.is_empty() {
        return Ok(());
    }
    if plugin_repos_busy(host).await {
        timers::schedule(host, timers::RECONCILE, 5_000).await;
        return Ok(());
    }
    let _ = host
        .call(services::PLUGIN_REPOS, "refresh_repos", json!({}))
        .await;
    let mut installs = Vec::new();
    let mut reverts = Vec::new();
    for (id, record) in std::mem::take(&mut state.pending) {
        if record.is_null() {
            reverts.push((id, record));
        } else {
            installs.push((id, record));
        }
    }
    let mut changed = reconcile_installs(host, state, installs).await;
    for (id, record) in reverts {
        let req = json!({"plugin_id": id, "repo_id": record["repo_id"]});
        if host
            .call(services::PLUGIN_REPOS, "revert_plugin", req)
            .await
            .is_err()
        {
            state.pending.insert(id, record);
        } else {
            changed += 1;
        }
    }
    if changed > 0 {
        let _ = host
            .call(
                "service.ui.app_updater",
                "update_components",
                json!({"count": changed, "background": true}),
            )
            .await;
    }
    Ok(())
}

async fn reconcile_installs(
    host: &impl Host,
    state: &mut Baseline,
    installs: Vec<(String, Value)>,
) -> usize {
    if installs.len() > 1
        && let Some(done) = try_batch_install(host, &installs).await
    {
        let mut changed = 0;
        for (id, record) in installs {
            if done.contains(&id) {
                changed += 1;
            } else {
                state.pending.insert(id, record);
            }
        }
        return changed;
    }
    let mut changed = 0;
    for (id, record) in installs {
        let req = json!({
            "plugin_id": id,
            "repo_id": record["repo_id"],
            "skip_reconcile": true
        });
        match host
            .call(services::PLUGIN_REPOS, "install_plugin", req)
            .await
        {
            Ok(_) => changed += 1,
            Err(error) if error.code == "superseded_by_bundled" => {}
            Err(_) => {
                state.pending.insert(id, record);
            }
        }
    }
    changed
}

async fn try_batch_install(
    host: &impl Host,
    installs: &[(String, Value)],
) -> Option<std::collections::BTreeSet<String>> {
    let plugins: Vec<Value> = installs
        .iter()
        .map(|(id, record)| {
            json!({
                "plugin_id": id,
                "repo_id": record["repo_id"],
                "skip_reconcile": true
            })
        })
        .collect();
    let res = host
        .call(
            services::PLUGIN_REPOS,
            "install_plugins",
            json!({ "plugins": plugins }),
        )
        .await
        .ok()?;
    let installed = res.get("installed")?.as_array()?;
    Some(
        installed
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
    )
}

pub(super) fn overlay_pending(rows: &mut Rows, state: &Baseline) {
    if state.pending.is_empty() {
        return;
    }
    let id = "plugins:plugin_repos.installed";
    let mut desired = rows.remove(id).unwrap_or(json!({}));
    for (name, reference) in &state.pending {
        if reference.is_null() {
            if let Some(map) = desired.as_object_mut() {
                map.remove(name);
            }
        } else {
            desired[name] = reference.clone();
        }
    }
    if desired.as_object().is_some_and(|m| !m.is_empty()) {
        rows.insert(id.into(), desired);
    }
}

