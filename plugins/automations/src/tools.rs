use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, RegisterToolReq};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api;
use crate::host::{Host, HostError, call_void, decode};
use crate::manifest::ID;
use crate::model::{CreateInput, KIND_MONITOR, KIND_SCHEDULE, Status, UpdateInput, public_view};
use crate::schedule::Trigger;
use crate::timer;

const TOOL_ACTIONS: [&str; 7] = [
    "create", "list", "update", "delete", "pause", "resume", "run_now",
];

pub(crate) async fn register_permission<H: Host>(host: &H) {
    use nacho_contracts::permissions::*;
    let mut spec = RegisterPermissionReq::tool_gate(
        ID,
        "Automations",
        "automations.manage",
        "Manage automations",
        0,
    )
    .with_scope(PermissionScope::CrossZone);
    spec.spec.isolated_default = Some(PermissionValue::Bool(true));
    let _ = call_void(host, services::PERMISSIONS, "register", &spec).await;
}
pub(crate) async fn register_tools<H: Host>(host: &H) {
    use nacho_contracts::permissions::PermissionReq;
    register_permission(host).await;
    for mut def in tool_defs() {
        if !def.name.starts_with("listener_") {
            def.parameters["properties"]["target_session_id"] = json!({"type":"string"});
        }
        let request = RegisterToolReq {
            required_permission: Some(PermissionReq::enabled("automations.manage")),
            plugin_id: ID.to_owned(),
            service: services::AUTOMATIONS.to_owned(),
            def,
        };
        let _ = call_void(host, services::TOOLS, "register_tool", &request).await;
    }
}

pub(crate) async fn unregister_tools<H: Host>(host: &H) {
    let _ = host
        .call(
            services::TOOLS,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
}

pub(crate) async fn invoke_tool<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let mut request = request;
    let target = request
        .arguments
        .as_object_mut()
        .and_then(|args| args.remove("target_session_id"))
        .map(decode::<String>)
        .transpose()?
        .unwrap_or_else(|| request.session_id.clone());
    let tool = request.tool_name.as_str();
    if tool.starts_with("listener_") && target != request.session_id {
        return Err(HostError::new(
            "invalid_listener",
            "Manage listeners from the target thread",
        ));
    }
    let zone = api::session_zone(host, &target).await?;
    let query = json!({"session_id":request.session_id,"target_zone_id":zone,"spec_id":"automations.manage"});
    if host.call(services::PERMISSIONS, "evaluate", query).await?["allowed"] != true {
        return Err(HostError::new(
            "zone_forbidden",
            "Cannot manage target automations",
        ));
    }
    if tool.starts_with("listener_") {
        return crate::listener::invoke(host, request).await;
    }
    let (family, action) = parse_tool_name(tool).ok_or_else(|| {
        HostError::new(
            "unknown_tool",
            format!("automations does not provide tool {tool}"),
        )
    })?;
    if family == timer::KIND && matches!(action, "create" | "update") {
        return timer::submit(host, request, &target).await;
    }
    match action {
        "create" => run_create(host, &target, family, request.arguments).await,
        "list" => run_list(host, family, &target, request.arguments).await,
        "update" => run_update(host, &target, family, request.arguments).await,
        _ => {
            let id = id_from_args(&request.arguments)?;
            timer::check_access(host, &target, family, &id).await?;
            manage(host, &target, action, &id).await
        }
    }
}

async fn manage(
    host: &impl Host,
    session: &str,
    action: &str,
    id: &str,
) -> Result<InvokeToolRes, HostError> {
    api::owned(host, session, id).await?;
    let (verb, item) = match action {
        "delete" => {
            api::delete(host, id).await?;
            return Ok(ok_json(
                format!("Deleted automation {id}"),
                &json!({ "id": id, "deleted": true }),
            ));
        }
        "pause" => ("Paused", api::pause(host, id).await?),
        "resume" => ("Resumed", api::resume_automation(host, id).await?),
        "run_now" => ("Ran", api::run_now(host, id).await?),
        _ => {
            return Err(HostError::new(
                "unknown_tool",
                "Unsupported automation action",
            ));
        }
    };
    Ok(ok_json(
        format!("{verb} automation {id}"),
        &public_view(&item),
    ))
}

fn parse_tool_name(name: &str) -> Option<(&'static str, &'static str)> {
    for (prefix, family) in [
        ("schedule_", KIND_SCHEDULE),
        ("monitor_", KIND_MONITOR),
        ("timer_", timer::KIND),
    ] {
        if let Some(action) = name.strip_prefix(prefix)
            && TOOL_ACTIONS.contains(&action)
        {
            let action = TOOL_ACTIONS
                .iter()
                .copied()
                .find(|candidate| *candidate == action)?;
            return Some((family, action));
        }
    }
    None
}

fn id_from_args(arguments: &Value) -> Result<String, HostError> {
    let id = arguments
        .get("id")
        .or_else(|| arguments.get("automation_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| HostError::new("missing_id", "id is required"))?;
    Ok(id.to_owned())
}

#[derive(Debug, Default, Deserialize)]
struct TriggerArgs {
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    run_at_ms: Option<u64>,
    #[serde(default)]
    at_ms: Option<u64>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    every_ms: Option<u64>,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    expression: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct CreateArgs {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    language: Option<String>,

    #[serde(default)]
    trigger: Option<TriggerArgs>,
    #[serde(default)]
    schedule: Option<TriggerArgs>,
    #[serde(default)]
    every_ms: Option<u64>,
    #[serde(default)]
    run_at_ms: Option<u64>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    max_runs: Option<u64>,
    #[serde(default)]
    expires_at_ms: Option<u64>,
}

async fn run_create<H: Host>(
    host: &H,
    session_id: &str,
    family: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: CreateArgs = decode(arguments)?;

    let now = host.now_ms();
    let trigger = trigger_from_create(&args, now)?;
    let prompt = args.prompt.or(args.message);
    let name = args
        .name
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| default_name(prompt.as_deref(), args.code.as_deref()));
    let input = CreateInput {
        kind: family.to_owned(),
        name,
        target_session_id: None,
        trigger,
        action: None,
        prompt,
        code: args.code,
        language: args.language,
        enabled: args.enabled.unwrap_or(true),
        max_runs: args.max_runs,
        expires_at_ms: args.expires_at_ms,
    };
    let item = api::create(host, session_id, input).await?;
    let summary = format!("Created {} {}", item.kind, item.id);
    Ok(ok_json(summary, &public_view(&item)))
}

fn trigger_from_create(args: &CreateArgs, now: u64) -> Result<Trigger, HostError> {
    if let Some(trigger) = args.trigger.as_ref().or(args.schedule.as_ref()) {
        return trigger_from_args(trigger, now);
    }
    let flat = TriggerArgs {
        kind: None,
        run_at_ms: args.run_at_ms,
        at_ms: None,
        delay_ms: args.delay_ms,
        every_ms: args.every_ms,
        cron: args.cron.clone(),
        expression: None,
    };
    trigger_from_args(&flat, now)
}

fn trigger_from_args(args: &TriggerArgs, now: u64) -> Result<Trigger, HostError> {
    let kind = args
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(kind) = kind {
        return match kind {
            "at" | "once" => trigger_at(args, now),
            "every" | "interval" => trigger_every(args),
            "cron" => trigger_cron(args),
            other => Err(HostError::new(
                "invalid_trigger",
                format!("unknown trigger type {other}; use at, every, or cron"),
            )),
        };
    }
    if let Some(run_at) = args.run_at_ms.or(args.at_ms) {
        return Ok(Trigger::At { run_at_ms: run_at });
    }
    if let Some(delay) = args.delay_ms {
        return Ok(Trigger::At {
            run_at_ms: now.saturating_add(delay),
        });
    }
    if let Some(every) = args.every_ms {
        return Ok(Trigger::Every { every_ms: every });
    }
    if let Some(expression) = args.cron.as_deref().or(args.expression.as_deref()) {
        return Ok(Trigger::Cron {
            expression: expression.to_owned(),
        });
    }
    Err(HostError::new(
        "invalid_trigger",
        "provide every_ms, run_at_ms, delay_ms, or cron",
    ))
}

fn trigger_at(args: &TriggerArgs, now: u64) -> Result<Trigger, HostError> {
    if let Some(run_at) = args.run_at_ms.or(args.at_ms) {
        return Ok(Trigger::At { run_at_ms: run_at });
    }
    if let Some(delay) = args.delay_ms {
        return Ok(Trigger::At {
            run_at_ms: now.saturating_add(delay),
        });
    }
    Err(HostError::new(
        "invalid_trigger",
        "at trigger requires run_at_ms or delay_ms",
    ))
}

fn trigger_every(args: &TriggerArgs) -> Result<Trigger, HostError> {
    let every = args
        .every_ms
        .ok_or_else(|| HostError::new("invalid_trigger", "every trigger requires every_ms"))?;
    Ok(Trigger::Every { every_ms: every })
}

fn trigger_cron(args: &TriggerArgs) -> Result<Trigger, HostError> {
    let expression = args
        .cron
        .as_deref()
        .or(args.expression.as_deref())
        .ok_or_else(|| HostError::new("invalid_trigger", "cron trigger requires expression"))?;
    Ok(Trigger::Cron {
        expression: expression.trim().to_owned(),
    })
}

fn default_name(prompt: Option<&str>, code: Option<&str>) -> String {
    let source = prompt
        .or(code)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Automation");
    let line = source.lines().next().unwrap_or(source).trim();
    let clipped: String = line.chars().take(64).collect();
    clipped
}

async fn run_list<H: Host>(
    host: &H,
    family: &str,
    session: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let include_done = arguments
        .get("include_done")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let zone = api::session_zone(host, session).await?;
    let items: Vec<Value> = api::list_all(host)
        .await?
        .into_iter()
        .filter(|item| item.kind == family)
        .filter(|item| item.zone_id == zone && item.target_session_id == session)
        .filter(|item| include_done || item.status != Status::Done)
        .map(|item| public_view(&item))
        .collect();
    let summary = format!("Listed {} {}s", items.len(), family);
    Ok(ok_json(summary, &json!({ "automations": items })))
}

#[derive(Debug, Default, Deserialize)]
struct UpdateArgs {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    automation_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    trigger: Option<TriggerArgs>,
    #[serde(default)]
    schedule: Option<TriggerArgs>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    language: Option<String>,

    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    max_runs: Option<u64>,
    #[serde(default)]
    expires_at_ms: Option<u64>,
    #[serde(default)]
    every_ms: Option<u64>,
    #[serde(default)]
    run_at_ms: Option<u64>,
    #[serde(default)]
    delay_ms: Option<u64>,
    #[serde(default)]
    cron: Option<String>,
}

async fn run_update<H: Host>(
    host: &H,
    session: &str,
    family: &str,
    arguments: Value,
) -> Result<InvokeToolRes, HostError> {
    let args: UpdateArgs = decode(arguments)?;
    let id = args
        .id
        .clone()
        .or_else(|| args.automation_id.clone())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| HostError::new("missing_id", "id is required"))?;
    api::owned(host, session, &id).await?;

    if id.starts_with("timer-") {
        return Err(HostError::new(
            "wrong_automation_kind",
            "Use timer_update in the owning thread",
        ));
    }
    if let Some(existing) = crate::store::load(host, &id).await?
        && existing.kind != family
    {
        return Err(HostError::new(
            "wrong_automation_kind",
            format!("{id} is a {}, not a {family}", existing.kind),
        ));
    }
    let trigger = update_trigger(&args, host.now_ms())?;
    let prompt = args.prompt.or(args.message);
    let input = UpdateInput {
        id,
        name: args.name,
        trigger,
        prompt,
        code: args.code,
        language: args.language,
        enabled: args.enabled,
        max_runs: args.max_runs,
        expires_at_ms: args.expires_at_ms,
        target_session_id: None,
    };
    let item = api::update(host, input).await?;
    Ok(ok_json(
        format!("Updated {} {}", item.kind, item.id),
        &public_view(&item),
    ))
}

fn update_trigger(args: &UpdateArgs, now: u64) -> Result<Option<Trigger>, HostError> {
    if let Some(trigger) = args.trigger.as_ref().or(args.schedule.as_ref()) {
        return trigger_from_args(trigger, now).map(Some);
    }
    let has_flat = args.run_at_ms.is_some()
        || args.delay_ms.is_some()
        || args.every_ms.is_some()
        || args.cron.is_some();
    if !has_flat {
        return Ok(None);
    }
    let flat = TriggerArgs {
        kind: None,
        run_at_ms: args.run_at_ms,
        at_ms: None,
        delay_ms: args.delay_ms,
        every_ms: args.every_ms,
        cron: args.cron.clone(),
        expression: None,
    };
    trigger_from_args(&flat, now).map(Some)
}

pub(crate) fn ok_json<T: serde::Serialize>(summary: String, value: &T) -> InvokeToolRes {
    let output = serde_json::to_string_pretty(value).unwrap_or_default();
    InvokeToolRes {
        ok: true,
        summary,
        output,
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: None,
    }
}

pub(crate) fn tool_defs() -> Vec<ToolDef> {
    let mut defs = Vec::new();
    for family in ["schedule", "monitor"] {
        defs.push(create_def(family));
        defs.push(list_def(family));
        defs.push(update_def(family));
        defs.push(id_def(family, "delete", "Delete an automation."));
        defs.push(id_def(
            family,
            "pause",
            "Pause an automation without deleting it.",
        ));
        defs.push(id_def(family, "resume", "Resume a paused automation."));
        defs.push(id_def(
            family,
            "run_now",
            "Run an active automation once now without changing its schedule.",
        ));
    }
    defs.extend(timer::definitions());
    defs.extend(crate::listener::definitions());
    defs
}

fn create_def(family: &str) -> ToolDef {
    let name = format!("{family}_create");
    let description = if family == "monitor" {
        "Create a code-first monitor. The code runs in the target thread workspace (JavaScript by default) on the trigger schedule; empty stdout means quiet, non-empty stdout with exit code 0 triggers the model with the rendered prompt. Supports every_ms, run_at_ms/delay_ms (one-shot), or a 5-field UTC cron expression."
    } else {
        "Create a scheduled task that sends a prompt to a thread on an interval, once at a time, or on a 5-field UTC cron expression. Can also run code that triggers a prompt when it prints output."
    };
    let common = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "prompt": { "type": "string", "description": "Prompt sent to the model. Monitors may use {{output}} and {{name}} placeholders." },
            "code": { "type": "string", "description": "Optional JavaScript code executed via code_exec. Non-empty stdout triggers the prompt when exit_code is 0." },
            "language": { "type": "string", "description": "Code language, defaults to js." },
            "target_session_id": { "type": "string", "description": "Thread to run in. Defaults to the calling thread." },
            "trigger": {
                "type": "object",
                "properties": {
                    "type": { "type": "string", "enum": ["at", "every", "cron"] },
                    "run_at_ms": { "type": "integer" },
                    "delay_ms": { "type": "integer" },
                    "every_ms": { "type": "integer" },
                    "cron": { "type": "string" }
                }
            },
            "every_ms": { "type": "integer" },
            "run_at_ms": { "type": "integer" },
            "delay_ms": { "type": "integer" },
            "cron": { "type": "string" },
            "enabled": { "type": "boolean" },
            "max_runs": { "type": "integer" },
            "expires_at_ms": { "type": "integer" }
        },
        "required": ["name"]
    });
    ToolDef {
        name,
        description: description.to_owned(),
        parameters: common,
    }
}

fn list_def(family: &str) -> ToolDef {
    ToolDef {
        name: format!("{family}_list"),
        description: format!(
            "List {family}s with status, next run time, run count and last result."
        ),
        parameters: json!({
            "type": "object",
            "properties": {
                "include_done": { "type": "boolean" },
                "target_session_id": { "type": "string" }
            }
        }),
    }
}

fn update_def(family: &str) -> ToolDef {
    ToolDef {
        name: format!("{family}_update"),
        description: format!("Update a {family} in place; omitted fields stay unchanged."),
        parameters: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "name": { "type": "string" },
                "prompt": { "type": "string" },
                "code": { "type": "string" },
                "language": { "type": "string" },
                "target_session_id": { "type": "string" },
                "enabled": { "type": "boolean" },
                "max_runs": { "type": "integer" },
                "expires_at_ms": { "type": "integer" },
                "trigger": { "type": "object" },
                "every_ms": { "type": "integer" },
                "run_at_ms": { "type": "integer" },
                "delay_ms": { "type": "integer" },
                "cron": { "type": "string" }
            },
            "required": ["id"]
        }),
    }
}

pub(crate) fn id_def(family: &str, action: &str, description: &str) -> ToolDef {
    ToolDef {
        name: format!("{family}_{action}"),
        description: description.to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "id": { "type": "string" }
            },
            "required": ["id"]
        }),
    }
}
