use super::*;
use nacho_contracts::agent::{LoopCheckpoint, TurnRes};

pub(super) struct Completion {
    pub id: u64,
    pub phase: LoopPhase,
    pub revision: Option<u64>,
}

impl Completion {
    pub fn checkpoint(cp: LoopCheckpoint) -> Self {
        Self {
            id: cp.turn_id,
            phase: normalize(cp.phase, cp.stop.as_ref()),
            revision: None,
        }
    }
    pub async fn response(host: &impl Host, res: &TurnRes) -> Self {
        if let Some(cp) = runtime::session_checkpoint(host, &res.session_id).await
            && cp.turn_id == res.turn_id
            && matches!(
                cp.phase,
                LoopPhase::Completed { .. } | LoopPhase::Failed { .. }
            )
        {
            return Self::checkpoint(cp);
        }
        Self {
            id: res.turn_id,
            phase: normalize(res.phase.clone(), res.stop.as_ref()),
            revision: None,
        }
    }
    pub fn failure(task: &DelegatedTask, error: &HostError) -> Self {
        Self {
            id: 0,
            phase: LoopPhase::Failed {
                error: error.message.clone(),
            },
            revision: Some(task.updated_seq),
        }
    }
}

fn normalize(phase: LoopPhase, stop: Option<&nacho_contracts::agent::TurnStop>) -> LoopPhase {
    if stop.is_some_and(|s| s.reason == "cancelled") {
        LoopPhase::Completed {
            answer: "Stopped.".into(),
        }
    } else {
        phase
    }
}

pub(super) async fn event(host: &impl Host, session: &str, payload: &Value) -> Option<Completion> {
    let id = payload["turn_id"].as_u64().unwrap_or_default();
    if let Some(cp) = runtime::try_checkpoint(host, session).await.ok()? {
        return (id == 0 || cp.turn_id == id).then(|| Completion::checkpoint(cp));
    }
    let phase = if payload["stop"]["reason"] == "cancelled" {
        LoopPhase::Completed {
            answer: "Stopped.".into(),
        }
    } else if let Some(error) = payload["error"].as_str() {
        LoopPhase::Failed {
            error: error.into(),
        }
    } else {
        LoopPhase::Completed {
            answer: payload["answer"].as_str()?.into(),
        }
    };
    Some(Completion {
        id,
        phase,
        revision: None,
    })
}

pub(super) async fn settle_task(
    host: &impl Host,
    id: &str,
    input: Completion,
    wake: bool,
) -> Result<DelegatedTask, HostError> {
    for _ in 0..8 {
        let old = load_required(host, id).await?;
        if !store::is_active(old.work_state)
            || input.revision.is_some_and(|seq| seq != old.updated_seq)
        {
            return Ok(old);
        }
        let mut turn = leases::turn(host, id).await?;
        if input.id > 0 && input.id <= turn.baseline_turn_id {
            return Ok(old);
        }
        let mut task = old.clone();
        let count = store::active_children_of(host, &task.child_session_id).await?;
        if !apply_phase(&mut task, &input.phase, count) || old.work_state == task.work_state {
            return Ok(old);
        }
        if turn.settled_turn_id == Some(input.id) && turn.settled_state == Some(task.work_state) {
            return Ok(old);
        }
        if task.summary.is_none() && task.work_state == WorkState::ResultAvailable {
            task.summary = runtime::latest_summary(host, &task.child_session_id).await;
        }
        task.delivered = false;
        task.updated_seq = store::next_seq(host).await?;
        let now = host.now_ms();
        task.finished_at_ms = (now > 0 && !store::is_active(task.work_state)).then_some(now);
        if !store::replace_task(host, &old, &task).await? {
            continue;
        }
        turn.settled_turn_id = Some(input.id);
        turn.settled_state = Some(task.work_state);
        turn.prior_result = None;
        let _ = leases::save_turn(host, &task, &turn).await;
        leases::clear(host, &task).await;
        mark_finished(host, &mut task).await;
        emit_updated(host, &task).await;
        notify_parent_of_settled(host, &task, wake).await;
        return Ok(task);
    }
    Err(HostError::new(
        "conflict",
        "Task settlement changed repeatedly",
    ))
}

pub(super) async fn failed_dispatch(
    host: &impl Host,
    task: &DelegatedTask,
    error: &HostError,
) -> Result<DelegatedTask, HostError> {
    let turn = leases::turn(host, &task.task_id).await?;
    if let Some(cp) = runtime::try_checkpoint(host, &task.child_session_id).await?
        && cp.turn_id > turn.baseline_turn_id
    {
        let mut input = Completion::checkpoint(cp);
        input.revision = Some(task.updated_seq);
        return settle_task(host, &task.task_id, input, true).await;
    }
    if let Some(prior) = turn.prior_result {
        return recovery::restore(host, task.clone(), prior).await;
    }
    settle_task(host, &task.task_id, Completion::failure(task, error), true).await
}
