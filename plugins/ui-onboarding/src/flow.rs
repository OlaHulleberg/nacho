use crate::{
    contributors::Contributors,
    host::{Host, HostError},
    state::{self, Page, State},
};
use nacho_contracts::ui::UiActionReq;
use serde_json::{Value, json};

pub(crate) async fn act(host: &impl Host, req: UiActionReq) -> Result<Value, HostError> {
    let Some((mut state, plugins)) = State::load(host).await else {
        return Ok(json!({"ok":false}));
    };
    if state.progress.is_some() {
        return Ok(json!({"ok":false}));
    }
    state.error = None;
    let result = transition(host, &plugins, &mut state, &req).await;
    state.progress = None;
    if let Err(ref error) = result {
        state.error = Some(error.message.clone());
    }
    if !matches!(result, Ok(true)) {
        state.save(host).await?;
    }
    Ok(json!({"ok":result.is_ok(),"message":state.error}))
}

async fn transition(
    host: &impl Host,
    c: &Contributors,
    s: &mut State,
    req: &UiActionReq,
) -> Result<bool, HostError> {
    use Page::*;
    let page = s.current(c);
    match (page, req.action_id.as_str()) {
        (Welcome | Error | Existing | New | Pair | Restore, "local") => {
            state::finish(host, "local").await?;
            return Ok(true);
        }
        (Welcome | Error, "discover") | (Existing | New, "switch") => {
            discover(host, c, s, req.action_id == "switch").await?;
        }
        (Existing | Error, "pair") => s.page = Pair,
        (Pair, "back") => {
            s.page = if s.account["status"] == "ExistingAccount" {
                Existing
            } else {
                Error
            }
        }
        (Existing, "sync") | (New, "deploy") | (Pair, "enroll") | (Restore, "restore") => {
            connect(host, c, s, req).await?;
            if s.page == Finish {
                state::finish(host, &c.entry.metadata.runtime_id).await?;
                return Ok(true);
            }
        }
        (Cloud, "continue") => s.page = if c.compute.is_some() { Compute } else { Agents },
        (Compute, "cli") => select_cli(host, c, s).await?,
        (Compute, "connect") => compute(host, c, s, &req.payload).await?,
        (Compute, "next") => {
            s.page = s.after_compute(c);
            if s.page == Finish {
                state::finish(host, &c.entry.metadata.runtime_id).await?;
                return Ok(true);
            }
        }
        (Compute | Agents, "back") => {
            s.page = if page == Agents && c.compute.is_some() {
                Compute
            } else {
                Cloud
            }
        }
        (Agents | Finish, "finish") => {
            state::finish(host, &c.entry.metadata.runtime_id).await?;
            return Ok(true);
        }
        _ => return Err(HostError::new("invalid_action", "This step has changed.")),
    }
    Ok(false)
}

async fn discover(
    host: &impl Host,
    c: &Contributors,
    s: &mut State,
    switch: bool,
) -> Result<(), HostError> {
    s.entry = Some(c.entry.plugin_id.clone());
    s.progress = Some(format!("Checking your {} account…", c.entry.metadata.label));
    s.save(host).await?;
    let payload = if switch {
        json!({"switch_account":true})
    } else {
        json!({})
    };
    s.page = Page::Error;
    s.account = Value::Null;
    let result = c.entry.action(host, "discover_account", payload).await?;
    s.page = match result["status"].as_str() {
        Some("ExistingAccount") => Page::Existing,
        Some("NewAccount") => Page::New,
        _ => {
            s.error = result["message"].as_str().map(str::to_owned);
            Page::Error
        }
    };
    s.account = result;
    Ok(())
}

fn field<'a>(payload: &'a Value, id: &str) -> &'a str {
    payload["fields"][id]
        .as_str()
        .or_else(|| payload[id].as_str())
        .unwrap_or_default()
        .trim()
}

fn enrollment(s: &State, payload: &Value) -> Result<Value, HostError> {
    if s.page != Page::Pair {
        let id = s.account["account_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| HostError::new("account", "Check the account again."))?;
        return Ok(json!({"account_id":id,"device_name":"Desktop"}));
    }
    let code = field(payload, "pair_code");
    let url = field(payload, "worker_url");
    if code.is_empty() || url.is_empty() {
        return Err(HostError::new(
            "pairing",
            "Enter the Worker URL and pairing code.",
        ));
    }
    let mut input = json!({"pair_code":code,"worker_url":url,"device_name":"Desktop"});
    let deployment = field(payload, "deployment_id");
    if !deployment.is_empty() {
        input["deployment_id"] = json!(deployment)
    }
    Ok(input)
}

fn merge_summary(target: &mut Value, summary: &Value) {
    if !summary.is_object() {
        return;
    }
    for key in ["boat_ready", "signed_in_harnesses"] {
        if !summary[key].is_null() {
            target[key] = summary[key].clone();
        }
    }
}

async fn connect(
    host: &impl Host,
    c: &Contributors,
    s: &mut State,
    req: &UiActionReq,
) -> Result<(), HostError> {
    let new = s.page == Page::New;
    let mut hydrated = false;
    if s.page != Page::Restore {
        let input = enrollment(s, &req.payload)?;
        let (action, progress) = if new {
            (
                "deploy_new_account",
                "Verifying signed release → Deploying Worker → Connecting",
            )
        } else {
            (
                "enroll_existing_account",
                "Enrolling this device → Syncing your workspace",
            )
        };
        s.progress = Some(progress.into());
        s.save(host).await?;
        let result = c.entry.action(host, action, input).await?;
        if result["ok"] != true {
            return Err(HostError::new(
                "connect",
                "Could not confirm the connection.",
            ));
        }
        if result["summary"].is_object() {
            s.account["summary"] = result["summary"].clone();
        }
        if result["sync"]["ok"] == true && result["sync"]["hydrated"] == true {
            hydrated = true;
            merge_summary(&mut s.account["summary"], &result["sync"]["summary"]);
        }
        s.page = if new { Page::Cloud } else { Page::Restore };
    }
    if !new && !hydrated {
        s.progress = Some("Restoring settings & threads…".into());
        s.save(host).await?;
        let sync = c.entry.action(host, "sync_now", json!({})).await?;
        if sync["ok"] != true || sync["hydrated"] == false {
            return Err(HostError::new("sync", "Settings could not be restored."));
        }
        merge_summary(&mut s.account["summary"], &sync["summary"]);
    }
    state::select(host, &c.entry.metadata.runtime_id).await?;
    s.page = if c.compute.is_some() && s.account["summary"]["boat_ready"] != true {
        Page::Compute
    } else {
        s.after_compute(c)
    };
    Ok(())
}

async fn select_cli(host: &impl Host, c: &Contributors, s: &mut State) -> Result<(), HostError> {
    if s.use_cli {
        s.use_cli = false;
        return Ok(());
    }
    let Some(service) = c
        .compute
        .as_ref()
        .and_then(|p| p.metadata.probe_service.as_deref())
    else {
        return Ok(());
    };
    let probe = host.call(service, "probe_connect", Value::Null).await?;
    if probe["cli_state"] != "authenticated" {
        return Err(HostError::new(
            "cli",
            "No local sign-in found. Paste your API key instead.",
        ));
    }
    s.use_cli = true;
    Ok(())
}

async fn compute(
    host: &impl Host,
    c: &Contributors,
    s: &mut State,
    payload: &Value,
) -> Result<(), HostError> {
    let Some(provider) = &c.compute else {
        return Ok(());
    };
    s.progress = Some(format!("Connecting to {}…", provider.metadata.label));
    s.save(host).await?;
    let input = json!({"use_cli":s.use_cli,"api_key":field(payload,"compute_key")});
    let result = provider.action(host, "connect_worker", input).await?;
    if result["connected"] != true {
        return Err(HostError::new(
            "compute",
            "Could not confirm the connection.",
        ));
    }
    s.account["summary"]["boat_ready"] = json!(true);
    Ok(())
}
