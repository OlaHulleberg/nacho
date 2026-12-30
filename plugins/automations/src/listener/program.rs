use super::*;
pub(super) use crate::program::mode;
use filter::invalid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    repository: String,
    events: Vec<String>,
    include_self: Option<bool>,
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
        if let Some(include_self) = settings.include_self {
            value["include_self"] = json!(include_self);
        }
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
    super::managed::check_hook(
        host,
        &item.target_session_id,
        &item.config.repository,
        false,
    )
    .await?;
    crate::program::verify_zone_at_most(host, &item.target_session_id, item.approved_zone.as_ref())
        .await?;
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
    super::managed::check_hook(
        host,
        &item.target_session_id,
        &item.config.repository,
        false,
    )
    .await?;
    crate::program::verify_zone_at_most(host, &item.target_session_id, item.approved_zone.as_ref())
        .await?;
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
    let code = item.config.code.as_deref().ok_or_else(conflict)?;
    crate::program::run(host, &item.target_session_id, code, event, guard).await
}
