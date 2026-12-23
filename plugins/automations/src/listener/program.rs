use super::*;
use filter::invalid;
use nacho_contracts::exec::CodeModeRunRes;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    repository: String,
    events: Vec<String>,
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    content = "config",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Trigger {
    Github(Settings),
}

pub(super) fn config(args: &Value, item: Option<&Listener>) -> Result<filter::Config, HostError> {
    let mut fields = args
        .as_object()
        .cloned()
        .ok_or_else(|| invalid("Expected listener arguments"))?;
    let mut value = if let Some(item) = item {
        fields.remove("id");
        if item.permission_mode.is_none() && !fields.contains_key("code") {
            return Err(invalid(
                "To migrate a legacy listener, provide JavaScript code",
            ));
        }
        let mut current = encode(&item.config)?;
        current["prompt"] = Value::Null;
        current
    } else {
        if let Some(enabled) = fields.remove("enabled") {
            let _: bool = decode(enabled)?;
        }
        json!({})
    };
    if let Some(trigger) = fields.remove("trigger") {
        let Trigger::Github(settings) = decode(trigger)?;
        if item.is_some_and(|i| i.config.repository != settings.repository) {
            return Err(invalid("Create a new listener to change repositories"));
        }
        value["repository"] = json!(settings.repository);
        value["events"] = json!(settings.events);
    }
    for (key, field) in fields {
        if !matches!(key.as_str(), "name" | "code" | "max_runs" | "expires_at_ms") {
            return Err(invalid(format!("Unexpected listener field: {key}")));
        }
        value[key] = field;
    }
    let config: filter::Config = decode(value)?;
    config.validate(true)?;
    Ok(config)
}

pub(super) fn event(kind: &str, id: &str, payload: &Value, timestamp: u64) -> Value {
    json!({"id":id,"source":"github","type":kind,"action":payload["action"],
        "timestamp":timestamp,"payload":payload})
}

pub(super) async fn mode(host: &impl Host, session: &str) -> Result<PermissionMode, HostError> {
    let checkpoint = host
        .call(
            services::SESSION,
            "get_checkpoint",
            json!({"session_id":session}),
        )
        .await?;
    let config = &checkpoint["checkpoint"]["model_config"];
    if !config.is_object() {
        return Err(invalid(
            "Cannot determine the owning thread's permission mode",
        ));
    }
    if !config["permission_mode"].is_null() {
        return decode(config["permission_mode"].clone());
    }
    let providers = host
        .call(services::PROVIDERS, "get_state", Value::Null)
        .await?;
    decode(providers["active_permission_mode"].clone())
}

pub(crate) async fn authorize_run(
    host: &impl Host,
    query: &Value,
) -> Result<Option<PermissionMode>, HostError> {
    let guard = &query["guard"];
    let Some(id) = guard["id"].as_str().filter(|id| webhook::valid_id(id)) else {
        return Ok(None);
    };
    let Some(item) = load(host, id).await? else {
        return Ok(None);
    };
    let Some(approved) = item.permission_mode else {
        return Ok(None);
    };
    let now = host.now_ms();
    if !item.enabled
        || item.changing_until > now
        || item.exhausted(now)
        || query["session"] != item.target_session_id
        || guard["revision"] != item.revision
    {
        return Ok(None);
    }
    let running = item.pending.front().is_some_and(|p| {
        matches!(p.task, Task::Input(_))
            && p.attempts == 1
            && p.lease_until > now
            && guard["delivery"] == p.delivery
    });
    if !running {
        return Ok(None);
    }
    let current = mode(host, &item.target_session_id).await?;
    Ok((current <= approved).then_some(current))
}

pub(super) async fn execute(
    host: &impl Host,
    item: &Listener,
    pending: &Pending,
) -> Result<(), HostError> {
    if pending.attempts != 1 {
        return Err(invalid(
            "Interrupted run; not replaying possible side effects",
        ));
    }
    let mode = mode(host, &item.target_session_id).await?;
    if item.permission_mode.is_none_or(|approved| mode > approved) {
        return Err(invalid(
            "Thread permission increased; use listener_update to authorize this change",
        ));
    }
    let guard = json!({"id":item.id,"revision":item.revision,"delivery":pending.delivery});
    let Task::Input(event) = &pending.task else {
        return Err(conflict());
    };
    let request = json!({
        "session_id":item.target_session_id,
        "code":item.config.code,
        "language":"js",
        "invocation":{"external":true,"call_id":format!("{}:{}", item.id, pending.delivery)},
        "timeout_ms":30_000,
        "bindings":{"event":event,"guard":guard}
    });
    let result: CodeModeRunRes = call_json(host, services::CODEMODE, "run", &request).await?;
    if let Some(approval) = result.pending {
        return Err(HostError::new("approval_pending", approval.summary));
    }
    if result.exit_code != 0 {
        return Err(invalid(result.stderr));
    }
    Ok(())
}
