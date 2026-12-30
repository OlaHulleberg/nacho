use nacho_contracts::llm::PermissionMode;
use serde_json::{Value, json};

use super::{KIND, invalid};
use crate::host::{Host, HostError};
use crate::model::{Action, Automation, Status, advance_after_run, bounded_output};
use crate::{api, program, store};

const LEASE_MS: u64 = 60_000;

pub(crate) async fn authorize_run(
    host: &impl Host,
    query: &Value,
) -> Result<Option<PermissionMode>, HostError> {
    let guard = &query["guard"];
    let Some(id) = guard["id"].as_str().filter(|id| id.starts_with("timer-")) else {
        return Ok(None);
    };
    let Some(item) = store::load(host, id).await? else {
        return Ok(None);
    };
    let Action::Program(timer) = &item.action else {
        return Ok(None);
    };
    let now = host.now_ms();
    if item.kind != KIND
        || item.status == Status::Paused
        || timer.lease_until_ms <= now
        || item.expires_at_ms.is_some_and(|at| at <= now)
        || query["session"] != item.target_session_id
        || guard["revision"] != timer.revision
        || guard["run"] != item.run_count
    {
        return Ok(None);
    }
    if api::session_zone(host,&item.target_session_id).await?!=item.zone_id {
        return Err(invalid("Timer target unavailable"));
    }
    crate::program::verify_zone_at_most(
        host,
        &item.target_session_id,
        timer.approved_zone.as_ref(),
    )
    .await?;
    let current = program::mode(host, &item.target_session_id).await?;
    Ok((current <= timer.permission_mode).then_some(current))
}

pub(super) fn exhausted(item: &Automation, now: u64) -> bool {
    item.max_runs.is_some_and(|limit| item.run_count >= limit)
        || item.expires_at_ms.is_some_and(|expires| expires <= now)
}

pub(crate) async fn tick(host: &impl Host, item: Automation, now: u64) -> Result<(), HostError> {
    let Action::Program(program) = &item.action else {
        return Err(invalid("Not a timer"));
    };
    let mut next = item.clone();
    if program.lease_deadline().is_some() {
        if let Action::Program(program) = &mut next.action {
            program.revoke();
        }
        next.last_status = Some("interrupted".into());
        next.last_output = Some("Run interrupted; not replaying potential side effects".into());
    } else if exhausted(&item, now) {
        next.status = Status::Done;
        next.next_run_at_ms = None;
    } else {
        return run(host, item, now, true).await.map(|_| ());
    }
    next.updated_at_ms = now;
    save(host, &item, &next).await?;
    api::emit_changed(host, &next).await;
    Ok(())
}

pub(crate) async fn run(
    host: &impl Host,
    record: Automation,
    now: u64,
    scheduled: bool,
) -> Result<Automation, HostError> {
    if record.status != Status::Active || exhausted(&record, now) {
        return Err(invalid("Timer is paused, expired or exhausted"));
    }
    let mut claimed = record.clone();
    let Action::Program(timer) = &mut claimed.action else {
        return Err(invalid("Not a timer"));
    };
    if timer.lease_until_ms > now {
        return Err(invalid("Timer is already running"));
    }
    timer.lease_until_ms = now.saturating_add(LEASE_MS);
    advance_after_run(&mut claimed, now, scheduled);
    if exhausted(&claimed, now) {
        claimed.status = Status::Done;
        claimed.next_run_at_ms = None;
    }
    claimed.last_run_at_ms = Some(now);
    claimed.last_status = Some("running".into());
    claimed.last_output = None;
    save(host, &record, &claimed).await?;
    let due = if scheduled {
        record.next_run_at_ms
    } else {
        None
    };
    let outcome = execute(host, &claimed, now, due).await;
    let mut item = claimed.clone();
    if let Action::Program(timer) = &mut item.action {
        timer.lease_until_ms = 0;
    }
    item.last_status = Some(
        match &outcome {
            Ok(()) => "completed",
            Err(e) if e.code == "approval_pending" => "approval_pending",
            Err(_) => "code_error",
        }
        .into(),
    );
    item.last_output = outcome.err().map(|e| bounded_output(&e.message));
    save(host, &claimed, &item).await?;
    api::emit_changed(host, &item).await;
    Ok(item)
}

async fn save(host: &impl Host, old: &Automation, new: &Automation) -> Result<(), HostError> {
    if !store::save_if_match(host, old, new).await? {
        return Err(HostError::new("conflict", "Timer changed concurrently"));
    }
    Ok(())
}

async fn execute(
    host: &impl Host,
    item: &Automation,
    now: u64,
    due: Option<u64>,
) -> Result<(), HostError> {
    let Action::Program(timer) = &item.action else {
        return Err(invalid("Not a timer"));
    };
    if api::session_zone(host,&item.target_session_id).await?!=item.zone_id {
        return Err(invalid("Timer target unavailable"));
    }
    crate::program::verify_zone_at_most(
        host,
        &item.target_session_id,
        timer.approved_zone.as_ref(),
    )
    .await?;
    if program::mode(host, &item.target_session_id).await? > timer.permission_mode {
        return Err(invalid(
            "Thread permission increased; reauthorize with timer_update",
        ));
    }
    let event = json!({
        "id":format!("{}-{}",item.id,item.run_count),
        "source":"timer","type":"timer","action":if due.is_some() {"scheduled"} else {"manual"},
        "timestamp":now,
        "payload":{
            "thread_id":item.target_session_id,"timer_id":item.id,"name":item.name,
            "trigger":item.trigger,"run_count":item.run_count,"scheduled_at_ms":due
        }
    });
    let guard = json!({"kind":KIND,"id":item.id,"revision":timer.revision,"run":item.run_count});
    program::run(host, &item.target_session_id, &timer.code, &event, guard).await
}
