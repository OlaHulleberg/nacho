use nacho_contracts::decision::DecisionHandlerReq;
use nacho_contracts::llm::PermissionMode;
use nacho_contracts::services;
use nacho_contracts::storage::{KvDeleteReq, KvGetReq, KvGetRes, KvPutReq};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, PendingToolCall};
use serde_json::{Value, json};

use super::{Plan, invalid, owner_mode};
use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::model::{Action, public_view};
use crate::{api, manifest, store, tools};

const NS: &str = "timer_approvals";

pub(super) async fn submit(
    host: &impl Host,
    request: InvokeToolReq,
    plan: Plan,
) -> Result<InvokeToolRes, HostError> {
    let item = &plan.next;
    let Action::Program(program) = &item.action else {
        return Err(invalid("Not a timer"));
    };
    if program.permission_mode == PermissionMode::FullAccess {
        return apply(host, plan).await;
    }
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| invalid("Cannot create approval id"))?;
    let id = format!("timer-{:032x}", u128::from_be_bytes(bytes));
    let summary = format!("{}: {} ({})", request.tool_name, item.name, item.id);
    let detail = format!(
        "Thread: {}\nTrigger: {}\nStatus: {}\nMax runs: {}\nExpires (ms): {}\nPermissions: {}\n\n{}",
        item.target_session_id,
        json!(item.trigger),
        json!(item.status),
        json!(item.max_runs),
        json!(item.expires_at_ms),
        json!(program.permission_mode),
        program.code
    );
    let tool = request.invocation.map(|invocation| {
        json!({
            "session_id":request.session_id,"call_id":invocation.call_id.unwrap_or_default(),
            "turn_id":invocation.turn_id,"external":invocation.external
        })
    });
    let decision = json!({"id":id,"request":{
        "session_id":request.session_id,"plugin_id":manifest::ID,
        "title":"Approve persistent CodeMode timer","summary":summary,"detail":detail,
        "kind":{"kind":"approval","actions":[
            {"id":"reject","label":"Reject","accepted":false},
            {"id":"accept","label":"Approve timer","accepted":true,"style":"primary"}
        ]},
        "handler":{"service":services::AUTOMATIONS,"method":"resolve_timer"},
        "tool":tool
    }});
    let put = KvPutReq {
        namespace: NS.into(),
        key: id.clone(),
        value: encode(&plan)?,
    };
    call_void(host, services::STORAGE, "kv_put", &put).await?;
    if let Err(error) = call_void(host, services::DECISIONS, "create", &decision).await {
        let _ = remove(host, &id).await;
        return Err(error);
    }
    let mut result = tools::ok_json(
        format!("Awaiting approval: {summary}"),
        &json!({"request_id":id,"status":"pending"}),
    );
    result.ok = false;
    result.pending = Some(PendingToolCall {
        request_id: id,
        summary,
        detail,
    });
    Ok(result)
}

async fn remove(host: &impl Host, id: &str) -> Result<(), HostError> {
    let delete = KvDeleteReq {
        namespace: NS.into(),
        key: id.into(),
    };
    call_void(host, services::STORAGE, "kv_delete", &delete).await
}

pub(crate) async fn resolve(host: &impl Host, input: Value) -> Result<Value, HostError> {
    let request: DecisionHandlerReq = decode(input)?;
    let id = request.request_id;
    let get = KvGetReq {
        namespace: NS.into(),
        key: id.clone(),
    };
    let result: KvGetRes = call_json(host, services::STORAGE, "kv_get", &get).await?;
    let plan: Plan = decode(
        result
            .value
            .ok_or_else(|| invalid("Unknown timer approval"))?,
    )?;
    remove(host, &id).await?;
    if request.action_id.as_deref() != Some("accept") {
        return Ok(json!({"ok":false,"status":"rejected","summary":"Timer rejected"}));
    }
    let result = apply(host, plan).await?;
    Ok(json!({"ok":true,"summary":result.summary,"output":result.output}))
}

async fn apply(host: &impl Host, plan: Plan) -> Result<InvokeToolRes, HostError> {
    let mut item = plan.next;
    let Action::Program(program) = &mut item.action else {
        return Err(invalid("Not a timer"));
    };
    if owner_mode(host, &item.target_session_id).await? != program.permission_mode {
        return Err(invalid("Thread permissions changed; resubmit the timer"));
    }
    program.approved_zone = crate::program::verify_zone_at_most(
        host,
        &item.target_session_id,
        program.approved_zone.as_ref(),
    )
    .await?;
    if !store::compare_save(host, plan.previous.as_ref(), &item).await? {
        return Err(HostError::new(
            "conflict",
            "Timer changed; review and retry",
        ));
    }
    api::emit_changed(host, &item).await;
    if let Err(error) = api::reschedule_timer(host).await {
        return Err(HostError::new(
            "timer_not_armed",
            format!(
                "Timer {} was saved but scheduling failed: {}. Check timer_list before retrying.",
                item.id, error.message
            ),
        ));
    }
    Ok(tools::ok_json(
        format!("Saved timer {}", item.id),
        &public_view(&item),
    ))
}
