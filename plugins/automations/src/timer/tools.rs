use nacho_contracts::llm::{PermissionMode, ToolDef};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{KIND, Plan, Program, approval, invalid, owner_mode};
use crate::host::{Host, HostError, decode};
use crate::model::{Action, Automation, CreateInput, UpdateInput, apply_update};
use crate::schedule::Trigger;
use crate::{program, store, tools};

pub(crate) fn definitions() -> Vec<ToolDef> {
    let timing = json!({
        "run_at_ms":{"type":"integer","minimum":1,"description":"One-shot Unix time in milliseconds."},
        "delay_ms":{"type":"integer","minimum":0,"description":"One shot after this many milliseconds."},
        "every_ms":{"type":"integer","minimum":1000},
        "cron":{"type":"string","description":"Five-field UTC cron."}
    });
    let mut properties = timing.clone();
    properties["trigger"] =
        json!({"type":"object","properties":timing,"additionalProperties":false});
    properties["name"] = json!({"type":"string","maxLength":160});
    properties["enabled"] = json!({"type":"boolean"});
    properties["code"] = json!({"type":"string","description":"Async CodeMode JS body. Use await tools.name(args), await listTools(), or await callTool(name,args). event.payload includes thread_id (owner), timer_id, name, trigger, run_count, scheduled_at_ms. To wake the owner: await tools.send_to_thread({thread_id:event.payload.thread_id,message:'...'})."});
    for field in ["max_runs", "expires_at_ms"] {
        properties[field] = json!({"type":"integer","minimum":1});
    }
    let mut defs = vec![ToolDef {
        name:"timer_create".into(),
        description:"Schedule trusted JavaScript in this top-level thread. Set exactly one of delay_ms, run_at_ms, every_ms or cron. Check conditions without a model: stdout and return values never prompt. Explicitly call tools.send_to_thread or tools.launch_thread to wake an agent.".into(),
        parameters:json!({"type":"object","properties":properties,"required":["name","code"],"additionalProperties":false}),
    }];
    properties["id"] = json!({"type":"string"});
    defs.push(ToolDef {
        name:"timer_update".into(),
        description:"Update or reauthorize a JavaScript timer owned by this thread. Omitted fields stay unchanged.".into(),
        parameters:json!({"type":"object","properties":properties,"required":["id"],"additionalProperties":false}),
    });
    defs.push(ToolDef {
        name: "timer_list".into(),
        description: "List this thread's JavaScript timers, next runs, counts and results.".into(),
        parameters: json!({"type":"object","properties":{"include_done":{"type":"boolean"}}}),
    });
    for (action, help) in [
        (
            "pause",
            "Pause this thread's timer and revoke in-flight calls.",
        ),
        ("resume", "Resume this thread's paused timer."),
        ("delete", "Delete this thread's timer."),
        (
            "run_now",
            "Execute this thread's active timer now. Counts toward max_runs; preserves the next scheduled time unless exhausted.",
        ),
    ] {
        defs.push(tools::id_def(KIND, action, help));
    }
    defs
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Timing {
    run_at_ms: Option<u64>,
    delay_ms: Option<u64>,
    every_ms: Option<u64>,
    cron: Option<String>,
}

impl Timing {
    fn trigger(self, now: u64) -> Result<Option<Trigger>, HostError> {
        let trigger = match (self.run_at_ms, self.delay_ms, self.every_ms, self.cron) {
            (None, None, None, None) => return Ok(None),
            (Some(run_at_ms), None, None, None) => Trigger::At { run_at_ms },
            (None, Some(delay), None, None) => Trigger::At {
                run_at_ms: now
                    .checked_add(delay)
                    .ok_or_else(|| invalid("delay_ms overflow"))?,
            },
            (None, None, Some(every_ms), None) => Trigger::Every { every_ms },
            (None, None, None, Some(expression)) => Trigger::Cron { expression },
            _ => return Err(invalid("Set only one time trigger")),
        };
        trigger.validate()?;
        Ok(Some(trigger))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Args {
    id: Option<String>,
    name: Option<String>,
    code: Option<String>,
    enabled: Option<bool>,
    max_runs: Option<u64>,
    expires_at_ms: Option<u64>,
    trigger: Option<Timing>,
    #[serde(flatten)]
    timing: Timing,
}

pub(crate) async fn submit(
    host: &impl Host,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    let session = &request.session_id;
    let args: Args = decode(request.arguments.clone())?;
    if request
        .arguments
        .as_object()
        .is_none_or(|fields| fields.values().any(Value::is_null))
    {
        return Err(invalid("Do not pass null timer fields"));
    }
    let now = host.now_ms();
    let flat = args.timing.trigger(now)?;
    let trigger = match (args.trigger, flat) {
        (None, trigger) => trigger,
        (Some(timing), None) => Some(
            timing
                .trigger(now)?
                .ok_or_else(|| invalid("Empty trigger"))?,
        ),
        _ => return Err(invalid("Set only one time trigger")),
    };
    let permission_mode = owner_mode(host, session).await?;
    let previous = match (request.tool_name.as_str(), args.id) {
        ("timer_update", Some(id)) => Some(super::owned(host, session, &id).await?),
        ("timer_create", None) => None,
        _ => return Err(invalid("Provide id only for timer_update")),
    };
    let input = UpdateInput {
        id: previous
            .as_ref()
            .map(|item| item.id.clone())
            .unwrap_or_default(),
        name: args.name,
        trigger,
        code: args.code,
        enabled: args.enabled,
        max_runs: args.max_runs,
        expires_at_ms: args.expires_at_ms,
        prompt: None,
        language: None,
        target_session_id: None,
    };
    let mut next = build(host, session, input, previous.as_ref(), permission_mode).await?;
    next.zone_id = crate::api::session_zone(host, session).await?;
    if super::execution::exhausted(&next, now) {
        next.status = crate::model::Status::Done;
        next.next_run_at_ms = None;
    }
    approval::submit(host, request, Plan { previous, next }).await
}

async fn build(
    host: &impl Host,
    session: &str,
    input: UpdateInput,
    previous: Option<&Automation>,
    mode: PermissionMode,
) -> Result<Automation, HostError> {
    if input
        .code
        .as_ref()
        .is_some_and(|s| s.len() > program::MAX_CODE_BYTES || s.trim().is_empty())
    {
        return Err(invalid("Expected 1–32768 bytes of JavaScript"));
    }
    if input.name.as_ref().is_some_and(|s| s.len() > 160) {
        return Err(invalid("Expected a short timer name"));
    }
    let now = host.now_ms();
    if let Some(old) = previous {
        let mut item = old.clone();
        apply_update(&mut item, input, now)?;
        let Action::Program(program) = &mut item.action else {
            return Err(invalid("Not a timer"));
        };
        if program.lease_deadline().is_some() {
            item.last_status = Some("interrupted".into());
        }
        program.revoke();
        program.permission_mode = mode;
        program.approved_zone = program::snapshot_zone(host, session).await?;
        return Ok(item);
    }
    let trigger = input
        .trigger
        .ok_or_else(|| invalid("Provide delay_ms, run_at_ms, every_ms or cron"))?;
    let code = input
        .code
        .ok_or_else(|| invalid("Timers require JavaScript code"))?;
    let action = Action::Program(Program {
        code,
        permission_mode: mode,
        approved_zone: program::snapshot_zone(host, session).await?,
        revision: 1,
        lease_until_ms: 0,
    });
    let create = CreateInput {
        kind: KIND.into(),
        name: input.name.unwrap_or_default(),
        trigger,
        action: Some(action),
        prompt: None,
        code: None,
        language: None,
        target_session_id: None,
        enabled: input.enabled.unwrap_or(true),
        max_runs: input.max_runs,
        expires_at_ms: input.expires_at_ms,
    };
    create.build(session, store::next_id(host, KIND).await?, now)
}
