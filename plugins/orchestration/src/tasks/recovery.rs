use super::*;
use leases::{Kind, PriorResult, TaskTurn};
use settlement::{Completion, settle_task};

fn due(host: &impl Host, task: &DelegatedTask) -> bool {
    static READS: std::sync::Mutex<BTreeMap<String, (u64, u64)>> =
        std::sync::Mutex::new(BTreeMap::new());
    let Ok(mut reads) = READS.lock() else {
        return true;
    };
    let now = host.now_ms();
    if now == 0 {
        return true;
    }
    if reads.len() > 2048 {
        reads.clear()
    }
    if reads
        .get(&task.task_id)
        .is_some_and(|&(seq, last)| seq == task.updated_seq && now.saturating_sub(last) < 1000)
    {
        return false;
    }
    reads.insert(task.task_id.clone(), (task.updated_seq, now));
    true
}

pub(crate) async fn reconcile_by_child_session(host: &impl Host, session: &str, throttle: bool) {
    if let Ok(Some(task)) = store::find_by_child_session(host, session).await
        && (!throttle || due(host, &task))
    {
        let _ = reconcile_task(host, &task.task_id).await;
    }
}

pub(super) async fn read(host: &impl Host, task: &mut DelegatedTask) {
    if due(host, task)
        && let Ok(updated) = reconcile_task(host, &task.task_id).await
    {
        *task = updated;
    }
}

pub(crate) async fn children(host: &impl Host, parent: &str) {
    if let Ok(tasks) = store::list_tasks(host).await {
        for task in tasks
            .into_iter()
            .filter(|t| t.parent_session_id == parent && store::is_active(t.work_state))
        {
            let _ = Box::pin(reconcile_task(host, &task.task_id)).await;
        }
    }
}

pub(crate) async fn reconcile_task(host: &impl Host, id: &str) -> Result<DelegatedTask, HostError> {
    Ok(reconcile(host, id).await?.0)
}

pub(super) async fn reconcile(
    host: &impl Host,
    id: &str,
) -> Result<(DelegatedTask, bool), HostError> {
    let task = load_required(host, id).await?;
    let child = &task.child_session_id;
    let updated = match task.work_state {
        WorkState::Working => return working(host, task).await,
        WorkState::WaitingForChildren => {
            children(host, child).await;
            let turn = leases::turn(host, id).await?;
            let input = Completion {
                id: turn.settled_turn_id.unwrap_or_default(),
                phase: LoopPhase::Completed {
                    answer: task.summary.clone().unwrap_or_default(),
                },
                revision: Some(task.updated_seq),
            };
            settle_task(host, id, input, false).await
        }
        _ => {
            leases::clear(host, &task).await;
            if !task.delivered {
                notify_parent_of_settled(host, &task, false).await
            }
            Ok(task)
        }
    }?;
    Ok((updated, false))
}

async fn working(
    host: &impl Host,
    task: DelegatedTask,
) -> Result<(DelegatedTask, bool), HostError> {
    let child = &task.child_session_id;
    let id = &task.task_id;
    if !matches!(
        runtime::try_is_session_running(host, child).await,
        Ok(false)
    ) {
        return Ok((task, false));
    }
    let cp = runtime::try_checkpoint(host, child)
        .await?
        .filter(|cp| !matches!(cp.phase, LoopPhase::Idle));
    let turn = leases::turn(host, id).await?;
    if let Some(cp) = cp.as_ref() {
        match cp.phase {
            LoopPhase::PendingApproval { .. } => return Ok((task, false)),
            LoopPhase::Completed { .. } | LoopPhase::Failed { .. }
                if cp.turn_id > turn.baseline_turn_id =>
            {
                return Ok((
                    settle_task(host, id, Completion::checkpoint(cp.clone()), false).await?,
                    false,
                ));
            }
            _ => {}
        }
    }
    if leases::leased(host, id).await? {
        return Ok((task, false));
    }
    if cp
        .as_ref()
        .is_none_or(|cp| cp.turn_id <= turn.baseline_turn_id)
        && let Some(prior) = turn.prior_result
    {
        return Ok((restore(host, task, prior).await?, false));
    }
    if cp.is_none() && task.task.trim().is_empty() {
        let error = HostError::new("lost_turn", "Missing subagent prompt and checkpoint");
        return Ok((
            settle_task(host, id, Completion::failure(&task, &error), false).await?,
            false,
        ));
    }
    let recover = cp.is_some()
        || task
            .started_at_ms
            .is_none_or(|start| host.now_ms().saturating_sub(start) > 10_000);
    let spawned = recover && spawn_task(host, id);
    Ok((task, spawned))
}

pub(super) async fn restore(
    host: &impl Host,
    task: DelegatedTask,
    prior: PriorResult,
) -> Result<DelegatedTask, HostError> {
    let mut restored = task.clone();
    restored.work_state = if prior.error.is_some() {
        WorkState::Failed
    } else {
        WorkState::ResultAvailable
    };
    restored.summary = prior.summary;
    restored.error = prior.error;
    restored.delivered = prior.delivered;
    restored.finished_at_ms = Some(host.now_ms());
    restored.updated_seq = store::next_seq(host).await?;
    if !store::replace_task(host, &task, &restored).await? {
        return load_required(host, &task.task_id).await;
    }
    leases::clear(host, &restored).await;
    emit_updated(host, &restored).await;
    if !restored.delivered {
        notify_parent_of_settled(host, &restored, false).await
    }
    mailbox::rearm_wake(host, &task.child_session_id).await?;
    timers::reconcile(host).await;
    Ok(restored)
}

pub(super) async fn start(host: &impl Host, task: DelegatedTask) -> Result<Option<u64>, HostError> {
    if matches!(task.work_state, WorkState::Cancelled | WorkState::Working) {
        return Ok(None);
    }
    let last = leases::turn(host, &task.task_id).await?;
    let baseline = runtime::try_checkpoint(host, &task.child_session_id)
        .await?
        .map_or(0, |cp| cp.turn_id)
        .max(last.settled_turn_id.unwrap_or_default())
        .max(last.baseline_turn_id);
    if !leases::acquire_exec_claim(host, &task, Kind::Followup, baseline).await? {
        return Ok(None);
    }
    let prior = PriorResult {
        summary: task.summary.clone(),
        error: task.error.clone(),
        delivered: task.delivered,
    };
    let turn = TaskTurn {
        baseline_turn_id: baseline,
        prior_result: Some(prior),
        ..Default::default()
    };
    if !leases::save_turn(host, &task, &turn).await? {
        return Ok(None);
    }
    let mut new = task.clone();
    new.work_state = WorkState::Working;
    new.delivered = false;
    new.summary = None;
    new.error = None;
    new.finished_at_ms = None;
    new.updated_seq = store::next_seq(host).await?;
    if !store::replace_task(host, &task, &new).await? {
        return Ok(None);
    }
    timers::reconcile(host).await;
    emit_updated(host, &new).await;
    Ok(Some(new.updated_seq))
}
