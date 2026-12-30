use nacho_contracts::agent::AutomationSource;
use nacho_contracts::timer::ScheduleTimerReq;
use sha2::{Digest, Sha256};

use super::*;
use crate::host::call_void;
use crate::webhook::Request;

pub(crate) const TOPIC: &str = "automations.listener";
const LEASE_MS: u64 = 60_000;
const MAX_PENDING: usize = 16;
const MAX_PENDING_BYTES: usize = 1_500_000;
const MAX_RECEIPTS: usize = 256;

pub(crate) async fn receive(host: &impl Host, req: Request) -> Result<u16, HostError> {
    if req.body.len() > webhook::MAX_BYTES {
        return Ok(413);
    }
    if !filter::valid_event(&req.event) || !webhook::valid_delivery(&req.delivery) {
        return Ok(400);
    }
    let Ok(payload @ Value::Object(_)) = serde_json::from_str(&req.body) else {
        return Ok(400);
    };
    let digest: [u8; 32] = Sha256::digest(req.body.as_bytes()).into();
    for _ in 0..RETRIES {
        let Some(item) = load(host, &req.id)
            .await?
            .filter(|i| i.target_session_id == req.session)
        else {
            return Ok(404);
        };
        if item.changing_until > host.now_ms() {
            return Ok(503);
        }
        if !item.enabled || item.exhausted(host.now_ms()) {
            return Ok(410);
        }
        if req.event == "ping" {
            return Ok(204);
        }
        if item
            .receipts
            .iter()
            .any(|r| r.delivery == req.delivery || r.digest == digest)
        {
            if !item.pending.is_empty() {
                arm(host, &item.id, 100).await?;
            }
            return Ok(204);
        }
        let mut next = item.clone();
        let status = enqueue(host, &mut next, &req, &payload, digest).await;
        if matches!(status, 429 | 410) {
            return Ok(status);
        }
        if save(host, Some(&item), &next).await? {
            if status == 202 {
                arm(host, &item.id, 100).await?;
            }
            changed(host, &next).await;
            return Ok(status);
        }
    }
    Err(conflict())
}

async fn enqueue(
    host: &impl Host,
    item: &mut Listener,
    req: &Request,
    payload: &Value,
    digest: [u8; 32],
) -> u16 {
    item.last_event = Some(req.event.clone());
    item.last_error = None;
    let result = if !item.config.matches(host, &req.event, payload).await {
        Ok(None)
    } else if item.permission_mode.is_some() {
        Ok(Some(Task::Input(program::event(
            &req.event,
            &req.delivery,
            payload,
            host.now_ms(),
        ))))
    } else {
        item.config
            .evaluate(&req.event, payload)
            .map(|p| p.map(Task::Prompt))
    };
    let status = match result {
        Ok(Some(task)) => {
            if item.pending.len() >= MAX_PENDING {
                return 429;
            }
            let reserved = item.run_count.saturating_add(item.pending.len() as u64);
            if item.config.max_runs.is_some_and(|max| reserved >= max) {
                return 410;
            }
            item.pending.push_back(Pending {
                delivery: req.delivery.clone(),
                event: req.event.clone(),
                task,
                attempts: 0,
                lease_until: 0,
            });
            if !serde_json::to_vec(&item.pending).is_ok_and(|data| data.len() <= MAX_PENDING_BYTES)
            {
                return 429;
            }
            item.last_status = Some("queued".into());
            202
        }
        Ok(None) => {
            item.last_status = Some("filtered".into());
            204
        }
        Err(error) => {
            item.last_status = Some("filter_error".into());
            item.last_error = Some(error.message);
            return 422;
        }
    };
    item.receipts.push_front(Receipt {
        delivery: req.delivery.clone(),
        digest,
    });
    item.receipts.truncate(MAX_RECEIPTS);
    status
}

pub(super) async fn arm(host: &impl Host, id: &str, delay_ms: u64) -> Result<(), HostError> {
    let request = ScheduleTimerReq {
        timer_id: Some(format!("automations:{id}")),
        delay_ms,
        topic: TOPIC.into(),
        payload: json!({ "id": id }),
        owner_plugin_id: crate::manifest::ID.into(),
    };
    call_void(host, services::TIMER, "schedule", &request).await
}

pub(crate) async fn restore(host: &impl Host) -> Result<(), HostError> {
    for item in list(host).await? {
        relay::schedule(host, &item, 500).await?;
        if item.enabled && !item.pending.is_empty() {
            arm(host, &item.id, 100).await?;
        }
    }
    Ok(())
}

pub(crate) async fn tick(host: &impl Host, id: &str) -> Result<(), HostError> {
    for _ in 0..RETRIES {
        let Some(item) = load(host, id).await? else {
            return Ok(());
        };
        if !item.enabled || item.pending.is_empty() {
            return Ok(());
        }
        let now = host.now_ms();
        if item.changing_until > now {
            return arm(host, id, item.changing_until - now).await;
        }
        let mut claimed = item.clone();
        if item.exhausted(now) {
            claimed.pending.clear();
            if save(host, Some(&item), &claimed).await? {
                return Ok(());
            }
            continue;
        }
        let Some(front) = claimed.pending.front_mut() else {
            return Ok(());
        };
        if front.lease_until > now {
            return arm(host, id, front.lease_until - now).await;
        }
        front.lease_until = now.saturating_add(LEASE_MS);
        front.attempts += 1;
        let pending = front.clone();
        if !save(host, Some(&item), &claimed).await? {
            continue;
        }
        arm(host, id, LEASE_MS).await?;
        let result = dispatch(host, &item, &pending).await;
        return finish(host, id, &pending, result.err()).await;
    }
    Err(conflict())
}

async fn dispatch(host: &impl Host, item: &Listener, pending: &Pending) -> Result<(), HostError> {
    let Task::Prompt(prompt) = &pending.task else {
        return program::execute(host, item, pending).await;
    };
    super::managed::check_hook(
        host,
        &item.target_session_id,
        &item.config.repository,
        false,
    )
    .await?;
    let source = AutomationSource {
        id: item.id.clone(),
        name: item.config.name.clone(),
        kind: "listener".into(),
        event: Some(pending.event.clone()),
    };
    crate::api::deliver_prompt(host, &item.target_session_id, prompt, source).await
}

async fn finish(
    host: &impl Host,
    id: &str,
    pending: &Pending,
    error: Option<HostError>,
) -> Result<(), HostError> {
    for _ in 0..RETRIES {
        let Some(item) = load(host, id).await? else {
            return Ok(());
        };
        let mut next = item.clone();
        let Some(front) = next.pending.front_mut() else {
            return Ok(());
        };
        if front.delivery != pending.delivery || front.attempts != pending.attempts {
            return Ok(());
        }
        next.last_event = Some(pending.event.clone());
        next.last_run_at_ms = Some(host.now_ms());
        next.last_error = error
            .as_ref()
            .map(|e| crate::model::bounded_output(&e.message));
        let delay = if matches!(pending.task, Task::Input(_)) {
            next.run_count += 1;
            next.last_status = Some(
                match error.as_ref().map(|e| e.code.as_str()) {
                    None => "completed",
                    Some("approval_pending") => "approval_pending",
                    Some(_) => "code_error",
                }
                .into(),
            );
            next.pending.pop_front();
            1_000
        } else if error.is_none() {
            next.run_count += 1;
            next.last_status = Some("delivered".into());
            next.pending.pop_front();
            1_000
        } else if pending.attempts >= 3 {
            next.last_status = Some("delivery_failed".into());
            next.pending.pop_front();
            next.receipts.retain(|r| r.delivery != pending.delivery);
            1_000
        } else {
            next.last_status = Some("retrying".into());
            front.lease_until = host.now_ms().saturating_add(5_000);
            5_000
        };
        if save(host, Some(&item), &next).await? {
            if next.enabled && !next.pending.is_empty() {
                arm(host, id, delay).await?;
            }
            changed(host, &next).await;
            return Ok(());
        }
    }
    Err(conflict())
}
