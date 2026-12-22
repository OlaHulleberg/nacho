use super::*;
use crate::{store, tasks};

use nacho_contracts::agent::LoopCheckpoint;
use nacho_contracts::orchestration::{
    DelegateTaskRes, DelegatedTask, ListTaskViewsReq, ListTaskViewsRes,
    OrchestratorCapabilitiesReq, OrchestratorCapabilitiesRes, TaskView,
};

struct CheckpointSpec<'a> {
    provider: &'a str,
    model: &'a str,
    base_url: Option<&'a str>,
    reasoning: Option<ReasoningEffort>,
    permission: Option<PermissionMode>,
    account: Option<&'a str>,
}

fn set_checkpoint(host: &FakeHost, session_id: &str, spec: CheckpointSpec<'_>) {
    let checkpoint = LoopCheckpoint {
        session_id: session_id.to_owned(),
        turn_id: 1,
        step: 1,
        max_steps: 32,
        phase: LoopPhase::PendingModel,
        model_config: ModelConfig {
            provider: spec.provider.to_owned(),
            model: spec.model.to_owned(),
            base_url: spec.base_url.map(str::to_owned),
            api_key: Some("sk-secret".to_owned()),
            max_tokens: None,
            reasoning_effort: spec.reasoning,
            reasoning_effort_value: None,
            account_id: spec.account.map(str::to_owned),
            permission_mode: spec.permission,
        },
        messages: Vec::new(),
        drop_on_compaction_indices: Vec::new(),
        supports_audio: None,
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    };
    host.checkpoints
        .lock()
        .unwrap()
        .insert(session_id.to_owned(), serde_json::to_value(checkpoint).unwrap());
}

fn set_phase_checkpoint(host: &FakeHost, session_id: &str, phase: LoopPhase) {
    let checkpoint = LoopCheckpoint {
        session_id: session_id.to_owned(),
        turn_id: 1,
        step: 1,
        max_steps: 32,
        phase,
        model_config: ModelConfig {
            provider: "mock".to_owned(),
            model: "mock-model".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
            reasoning_effort_value: None,
            account_id: None,
            permission_mode: None,
        },
        messages: Vec::new(),
        drop_on_compaction_indices: Vec::new(),
        supports_audio: None,
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    };
    host.checkpoints
        .lock()
        .unwrap()
        .insert(session_id.to_owned(), serde_json::to_value(checkpoint).unwrap());
}

fn wave_provider_state() -> ProviderStateRes {
    let mut claude = provider_preset(
        "acp_claude",
        "acp:claude",
        "",
        &["claude-sonnet", "claude-opus"],
    );
    claude.supported_permission_modes =
        vec![PermissionMode::Supervised, PermissionMode::Auto];
    let mut clamped = provider_preset(
        "clamped",
        "clamped-proto",
        "https://clamped.test/v1",
        &["clamped-model"],
    );
    clamped.supported_permission_modes = vec![PermissionMode::Auto];
    ProviderStateRes {
        providers: vec![
            provider_preset(
                "acp_opencode",
                "acp:opencode",
                "",
                &["opencode-default", "opencode-alt"],
            ),
            claude,
            provider_preset("acp_codex", "acp:codex", "", &["codex-default"]),
            provider_preset(
                "openai",
                "openai-compatible",
                "https://api.openai.com/v1",
                &["gpt-4.1", "o3-mini"],
            ),
            provider_preset(
                "deepseek",
                "openai-compatible",
                "https://api.deepseek.com/v1",
                &["deepseek-chat", "deepseek-reasoner"],
            ),
            clamped,
        ],
        active_provider_id: "acp_opencode".to_owned(),
        active_model: "opencode-default".to_owned(),
        active_account_id: None,
        active_reasoning_effort: Some(ReasoningEffort::Medium),
        active_reasoning_effort_value: None,
        active_reasoning_options: Vec::new(),
        active_reasoning_levels: vec![
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
        ],
        active_permission_mode: PermissionMode::Auto,
        active_permission_modes: PermissionMode::ALL.to_vec(),
        active_supports_audio: Some(false),
        active_supports_vision: false,
        ready: true,
    }
}

fn install_runtimes(host: &FakeHost, ids: &[&str], default_id: &str) {
    let runtimes = ids.iter().map(|id| runtime_target(id)).collect();
    *host.runtimes.lock().unwrap() = Some(ListRuntimesRes {
        runtimes,
        default_runtime_id: default_id.to_owned(),
    });
}

fn base_delegate(parent_session_id: &str) -> DelegateTaskReq {
    DelegateTaskReq {
        parent_session_id: parent_session_id.to_owned(),
        task: "Do work".to_owned(),
        title: Some("Work".to_owned()),
        role: TaskRole::Implementation,
        mode: TaskMode::Wait,
        isolation: WorkspaceIsolation::Shared,
        provider_id: None,
        model: None,
        reasoning_effort: None,
        permission_mode: None,
        runtime_id: None,
    }
}

fn delegate(host: &FakeHost, req: DelegateTaskReq) -> Result<DelegateTaskRes, HostError> {
    let value = run(api::dispatch(
        host,
        services::ORCHESTRATION,
        "delegate_task",
        serde_json::to_value(req).unwrap(),
    ))?;
    Ok(serde_json::from_value(value).unwrap())
}

fn settled_task(
    task_id: &str,
    parent: &str,
    child: &str,
    title: &str,
    seq: u64,
) -> DelegatedTask {
    let mut task = sample_task(task_id, parent, child, 1);
    task.title = title.to_owned();
    task.work_state = WorkState::ResultAvailable;
    task.summary = Some(format!("done {task_id}"));
    task.started_at_ms = Some(100);
    task.finished_at_ms = Some(200);
    task.created_seq = seq;
    task.updated_seq = seq;
    task
}

fn parent_run_count(host: &FakeHost, session_id: &str) -> usize {
    host.run_turns
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.session_id == session_id)
        .count()
}

fn cross_host() -> FakeHost {
    let host = FakeHost::default();
    *host.provider_state.lock().unwrap() = Some(wave_provider_state());
    install_runtimes(&host, &["local"], "local");
    set_checkpoint(
        &host,
        "root-cross",
        CheckpointSpec {
            provider: "acp:opencode",
            model: "opencode-default",
            base_url: None,
            reasoning: Some(ReasoningEffort::High),
            permission: Some(PermissionMode::Auto),
            account: Some("work"),
        },
    );
    host
}

fn last_resolve_request(host: &FakeHost) -> Value {
    host.resolve_requests
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap()
}

#[test]
fn cross_harness_delegates_use_target_provider_models() {
    let host = cross_host();
    let claude = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("acp_claude".to_owned()),
            ..base_delegate("root-cross")
        },
    )
    .unwrap();
    assert_eq!(claude.task.provider_id.as_deref(), Some("acp_claude"));
    assert_eq!(claude.task.model.as_deref(), Some("claude-sonnet"));
    assert_eq!(claude.task.reasoning_effort, None);
    let request = last_resolve_request(&host);
    assert!(request["account_id"].is_null());
    assert!(request["reasoning_effort"].is_null());
    let codex = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("acp_codex".to_owned()),
            ..base_delegate("root-cross")
        },
    )
    .unwrap();
    assert_eq!(codex.task.model.as_deref(), Some("codex-default"));
    let api = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("openai".to_owned()),
            ..base_delegate("root-cross")
        },
    )
    .unwrap();
    assert_eq!(api.task.provider_id.as_deref(), Some("openai"));
    assert_eq!(api.task.model.as_deref(), Some("gpt-4.1"));
    assert_eq!(api.task.reasoning_effort, None);
}

#[test]
fn same_provider_delegate_inherits_parent_model_and_account() {
    let host = cross_host();
    let same = delegate(&host, base_delegate("root-cross")).unwrap();
    assert_eq!(same.task.provider_id.as_deref(), Some("acp_opencode"));
    assert_eq!(same.task.model.as_deref(), Some("opencode-default"));
    assert_eq!(same.task.reasoning_effort, Some(ReasoningEffort::High));
    assert_eq!(same.task.permission_mode, Some(PermissionMode::Auto));
    let request = last_resolve_request(&host);
    assert_eq!(request["account_id"], json!("work"));
}

#[test]
fn inherited_openai_compatible_provider_matches_base_url_and_model() {
    let host = FakeHost::default();
    let mut state = wave_provider_state();
    state.active_provider_id = "openai".to_owned();
    state.active_model = "gpt-4.1".to_owned();
    state.active_reasoning_effort = Some(ReasoningEffort::Low);
    *host.provider_state.lock().unwrap() = Some(state);
    install_runtimes(&host, &["local"], "local");
    set_checkpoint(
        &host,
        "root-compat",
        CheckpointSpec {
            provider: "openai-compatible",
            model: "deepseek-reasoner",
            base_url: Some("https://api.deepseek.com/v1/"),
            reasoning: Some(ReasoningEffort::Medium),
            permission: Some(PermissionMode::Auto),
            account: Some("work"),
        },
    );
    let same = delegate(&host, base_delegate("root-compat")).unwrap();
    assert_eq!(same.task.provider_id.as_deref(), Some("deepseek"));
    assert_eq!(same.task.model.as_deref(), Some("deepseek-reasoner"));
    assert_eq!(same.task.reasoning_effort, Some(ReasoningEffort::Medium));
    let requests = host.resolve_requests.lock().unwrap().clone();
    let inherited = requests.last().unwrap();
    assert_eq!(inherited["provider_id"], json!("deepseek"));
    assert_eq!(inherited["account_id"], json!("work"));
    assert_eq!(inherited["reasoning_effort"], json!("medium"));
    let crossed = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("openai".to_owned()),
            ..base_delegate("root-compat")
        },
    )
    .unwrap();
    assert_eq!(crossed.task.provider_id.as_deref(), Some("openai"));
    assert_eq!(crossed.task.model.as_deref(), Some("gpt-4.1"));
    assert_eq!(crossed.task.reasoning_effort, Some(ReasoningEffort::Low));
    let requests = host.resolve_requests.lock().unwrap().clone();
    assert!(requests.last().unwrap()["account_id"].is_null());
}

fn restricted_host() -> FakeHost {
    let host = FakeHost::default();
    *host.provider_state.lock().unwrap() = Some(wave_provider_state());
    install_runtimes(&host, &["local", "cloudflare"], "local");
    set_checkpoint(
        &host,
        "root-perm",
        CheckpointSpec {
            provider: "acp:opencode",
            model: "opencode-default",
            base_url: None,
            reasoning: None,
            permission: Some(PermissionMode::Supervised),
            account: None,
        },
    );
    host
}

#[test]
fn explicit_invalid_provider_model_and_reasoning_are_rejected() {
    let host = restricted_host();
    let unknown = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("ghost".to_owned()),
            ..base_delegate("root-perm")
        },
    )
    .unwrap_err();
    assert_eq!(unknown.code, "unknown_provider");
    let bad_model = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("openai".to_owned()),
            model: Some("nope".to_owned()),
            ..base_delegate("root-perm")
        },
    )
    .unwrap_err();
    assert_eq!(bad_model.code, "invalid_model");
    let bad_reasoning = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("openai".to_owned()),
            reasoning_effort: Some(ReasoningEffort::Extra),
            ..base_delegate("root-perm")
        },
    )
    .unwrap_err();
    assert_eq!(bad_reasoning.code, "invalid_reasoning_effort");
    assert!(host.sessions.lock().unwrap().is_empty());
}

#[test]
fn explicit_invalid_permission_runtime_and_isolation_are_rejected() {
    let host = restricted_host();
    let elevated = delegate(
        &host,
        DelegateTaskReq {
            permission_mode: Some(PermissionMode::FullAccess),
            ..base_delegate("root-perm")
        },
    )
    .unwrap_err();
    assert_eq!(elevated.code, "permission_mode_exceeds_parent");
    let unknown_runtime = delegate(
        &host,
        DelegateTaskReq {
            runtime_id: Some("ghost-rt".to_owned()),
            ..base_delegate("root-perm")
        },
    )
    .unwrap_err();
    assert_eq!(unknown_runtime.code, "unknown_runtime");
    let worktree = delegate(
        &host,
        DelegateTaskReq {
            isolation: WorkspaceIsolation::Worktree,
            runtime_id: Some("cloudflare".to_owned()),
            ..base_delegate("root-perm")
        },
    )
    .unwrap_err();
    assert_eq!(worktree.code, "worktree_unsupported_runtime");
    assert!(host.sessions.lock().unwrap().is_empty());
}

#[test]
fn provider_clamped_permission_elevation_is_rejected() {
    let host = FakeHost::default();
    *host.provider_state.lock().unwrap() = Some(wave_provider_state());
    install_runtimes(&host, &["local"], "local");
    set_checkpoint(
        &host,
        "root-clamp",
        CheckpointSpec {
            provider: "acp:opencode",
            model: "opencode-default",
            base_url: None,
            reasoning: None,
            permission: Some(PermissionMode::Supervised),
            account: None,
        },
    );
    let clamped = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("clamped".to_owned()),
            ..base_delegate("root-clamp")
        },
    )
    .unwrap_err();
    assert_eq!(clamped.code, "permission_mode_exceeds_parent");
    let unsupported = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("clamped".to_owned()),
            permission_mode: Some(PermissionMode::Supervised),
            ..base_delegate("root-clamp")
        },
    )
    .unwrap_err();
    assert_eq!(unsupported.code, "invalid_permission_mode");
    assert!(host.sessions.lock().unwrap().is_empty());
}

#[test]
fn explicit_target_failure_never_falls_back_to_mock() {
    let host = FakeHost::default();
    let err = delegate(
        &host,
        DelegateTaskReq {
            provider_id: Some("acp_claude".to_owned()),
            ..base_delegate("root-missing")
        },
    )
    .unwrap_err();
    assert_eq!(err.code, "provider_not_ready");
    assert!(host.sessions.lock().unwrap().is_empty());
}

#[test]
fn capabilities_advertise_harnesses_models_and_runtime_isolation() {
    let host = FakeHost::default();
    *host.provider_state.lock().unwrap() = Some(wave_provider_state());
    install_runtimes(&host, &["local", "cloudflare"], "local");
    let req = OrchestratorCapabilitiesReq {
        session_id: Some("root-caps".to_owned()),
        search: None,
        provider_id: None,
    };
    let caps: OrchestratorCapabilitiesRes = call_orch(
        &host,
        "orchestrator_capabilities",
        serde_json::to_value(req).unwrap(),
    );
    assert_eq!(caps.inherited_provider_id.as_deref(), Some("acp_opencode"));
    assert_eq!(caps.inherited_model.as_deref(), Some("opencode-default"));
    assert_eq!(
        caps.isolation_modes,
        vec![WorkspaceIsolation::Shared, WorkspaceIsolation::Worktree]
    );
    let claude = caps
        .providers
        .iter()
        .find(|provider| provider.provider_id == "acp_claude")
        .unwrap();
    assert!(claude.models.iter().any(|model| model.id == "claude-sonnet"));
    assert!(claude.models[0]
        .reasoning_levels
        .contains(&ReasoningEffort::High));
    assert_eq!(
        claude.permission_modes,
        vec![PermissionMode::Supervised, PermissionMode::Auto]
    );
    assert_eq!(caps.runtimes.len(), 2);
    assert!(caps
        .runtimes
        .iter()
        .all(|runtime| runtime.status == "ready"));
    host.thread_runtimes
        .lock()
        .unwrap()
        .insert("cloud-caps".to_owned(), "cloudflare".to_owned());
    let cloud_req = OrchestratorCapabilitiesReq {
        session_id: Some("cloud-caps".to_owned()),
        search: None,
        provider_id: None,
    };
    let cloud: OrchestratorCapabilitiesRes = call_orch(
        &host,
        "orchestrator_capabilities",
        serde_json::to_value(cloud_req).unwrap(),
    );
    assert_eq!(cloud.inherited_runtime_id.as_deref(), Some("cloudflare"));
    assert_eq!(cloud.isolation_modes, vec![WorkspaceIsolation::Shared]);
}

#[test]
fn shared_workspace_binding_is_transitive_to_root() {
    let host = FakeHost::default();
    install_runtimes(&host, &["local"], "local");
    let first = delegate(&host, base_delegate("root-ws")).unwrap();
    let first_child = first.task.child_session_id.clone();
    let kv = host.kv.lock().unwrap();
    assert_eq!(
        kv.get(&("orchestration_workspace".to_owned(), first_child.clone())),
        Some(&json!({ "root_session_id": "root-ws" }))
    );
    drop(kv);
    let second = delegate(&host, base_delegate(&first_child)).unwrap();
    let second_child = second.task.child_session_id.clone();
    let kv = host.kv.lock().unwrap();
    assert_eq!(
        kv.get(&("orchestration_workspace".to_owned(), second_child)),
        Some(&json!({ "root_session_id": "root-ws" }))
    );
    drop(kv);
    let views: ListTaskViewsRes = call_orch(
        &host,
        "list_task_views",
        serde_json::to_value(ListTaskViewsReq {
            root_session_id: Some("root-ws".to_owned()),
            parent_session_id: None,
        })
        .unwrap(),
    );
    assert_eq!(views.tasks.len(), 2);
    let none: ListTaskViewsRes = call_orch(
        &host,
        "list_task_views",
        serde_json::to_value(ListTaskViewsReq {
            root_session_id: Some("other-root".to_owned()),
            parent_session_id: None,
        })
        .unwrap(),
    );
    assert!(none.tasks.is_empty());
}

#[test]
fn task_updated_events_are_compact_and_safe() {
    let host = FakeHost::default();
    install_runtimes(&host, &["local"], "local");
    let created = delegate(&host, base_delegate("root-ev")).unwrap();
    let events = host.events.lock().unwrap().get("root-ev").cloned().unwrap();
    let updated = events
        .iter()
        .rev()
        .find(|event| event.kind == "delegated_task_updated")
        .unwrap();
    let payload = updated.payload.clone();
    let object = payload.as_object().unwrap();
    for forbidden in [
        "task",
        "role",
        "api_key",
        "base_url",
        "account_id",
        "model_config",
        "worktree_path",
    ] {
        assert!(!object.contains_key(forbidden));
    }
    let view: TaskView = serde_json::from_value(payload).unwrap();
    assert_eq!(view.task_id, created.task.task_id);
    assert_eq!(view.work_state, WorkState::ResultAvailable);
    assert!(view.started_at_ms.is_some());
    assert!(view.finished_at_ms.is_some());
    assert_eq!(view.revision, created.task.updated_seq);
}

fn remote_view(revision: u64, title: &str) -> TaskView {
    TaskView {
        task_id: "task-remote".to_owned(),
        parent_session_id: "root-ev".to_owned(),
        child_session_id: "sub-remote".to_owned(),
        title: title.to_owned(),
        work_state: WorkState::Failed,
        provider_id: Some("openai".to_owned()),
        model: Some("gpt-4.1".to_owned()),
        reasoning_effort: None,
        summary: None,
        error: Some("boom".to_owned()),
        started_at_ms: Some(10),
        finished_at_ms: Some(20),
        revision,
    }
}

#[test]
fn task_views_merge_projected_revisions_without_mutating_delivered() {
    let host = FakeHost::default();
    install_runtimes(&host, &["local"], "local");
    delegate(&host, base_delegate("root-ev")).unwrap();
    for view in [remote_view(7, "Remote"), remote_view(4, "Older")] {
        run(tasks::ingest_session_event(
            &host,
            &json!({
                "session_id": "root-ev",
                "kind": "delegated_task_updated",
                "replayed": true,
                "payload": serde_json::to_value(&view).unwrap()
            }),
        ));
    }
    let mut undelivered = sample_task("task-undelivered", "root-ev", "sub-undelivered", 1);
    undelivered.work_state = WorkState::ResultAvailable;
    undelivered.updated_seq = 9;
    run(store::save_task(&host, &undelivered)).unwrap();
    let views: ListTaskViewsRes = call_orch(
        &host,
        "list_task_views",
        serde_json::to_value(ListTaskViewsReq {
            root_session_id: None,
            parent_session_id: Some("root-ev".to_owned()),
        })
        .unwrap(),
    );
    assert_eq!(views.tasks.len(), 3);
    let projected = views
        .tasks
        .iter()
        .find(|view| view.task_id == "task-remote")
        .unwrap();
    assert_eq!(projected.title, "Remote");
    assert_eq!(projected.revision, 7);
    let stored = run(store::load_task(&host, "task-undelivered"))
        .unwrap()
        .unwrap();
    assert!(!stored.delivered);
}

#[test]
fn wakeup_waits_for_busy_parent_and_retries_after_agent_done() {
    let host = FakeHost::default();
    host.running_sessions
        .lock()
        .unwrap()
        .push("parent-race".to_owned());
    let task = settled_task("task-race", "parent-race", "child-race", "Race", 5);
    run(store::save_task(&host, &task)).unwrap();
    run(tasks::notify_parent_of_settled(&host, &task, true));
    let stored = run(store::load_task(&host, "task-race")).unwrap().unwrap();
    assert!(!stored.delivered);
    assert_eq!(
        run(store::load_pending_wakeups(&host, "parent-race"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(parent_run_count(&host, "parent-race"), 0);
    host.running_sessions.lock().unwrap().clear();
    *host.spawn_enabled.lock().unwrap() = true;
    run(tasks::on_session_done(&host, "parent-race"));
    let calls = host.spawn_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, "_retry_pending_wakeups");
    assert_eq!(calls[0].2["parent_session_id"], json!("parent-race"));
    let _: Value = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "_retry_pending_wakeups",
        calls[0].2.clone(),
    ))
    .unwrap();
    let stored = run(store::load_task(&host, "task-race")).unwrap().unwrap();
    assert!(stored.delivered);
    assert!(run(store::load_pending_wakeups(&host, "parent-race"))
        .unwrap()
        .is_empty());
    assert_eq!(parent_run_count(&host, "parent-race"), 1);
}

#[test]
fn failed_parent_turn_leaves_wakeup_pending_until_successful_retry() {
    let host = FakeHost::default();
    host.fail_sessions
        .lock()
        .unwrap()
        .insert("parent-fail".to_owned());
    let task = settled_task("task-fail", "parent-fail", "child-fail", "Fail", 5);
    run(store::save_task(&host, &task)).unwrap();
    run(tasks::notify_parent_of_settled(&host, &task, true));
    let stored = run(store::load_task(&host, "task-fail")).unwrap().unwrap();
    assert!(!stored.delivered);
    assert_eq!(
        run(store::load_pending_wakeups(&host, "parent-fail"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(parent_run_count(&host, "parent-fail"), 1);
    assert!(host
        .events
        .lock()
        .unwrap()
        .get("parent-fail")
        .is_none_or(|events| events.is_empty()));
    host.fail_sessions.lock().unwrap().clear();
    let _: Value = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "_retry_pending_wakeups",
        json!({ "parent_session_id": "parent-fail", "delay_ms": 0 }),
    ))
    .unwrap();
    let stored = run(store::load_task(&host, "task-fail")).unwrap().unwrap();
    assert!(stored.delivered);
    assert!(run(store::load_pending_wakeups(&host, "parent-fail"))
        .unwrap()
        .is_empty());
    assert_eq!(parent_run_count(&host, "parent-fail"), 2);
}

#[test]
fn explicit_cancel_suppresses_autonomous_wakeup() {
    let host = FakeHost::default();
    let mut task = sample_task("task-cancel", "parent-cancel", "child-cancel", 1);
    task.updated_seq = 3;
    run(store::save_task(&host, &task)).unwrap();
    run(store::enqueue_pending_wakeup(&host, "parent-cancel", "task-cancel", 3)).unwrap();
    let cancelled: nacho_contracts::orchestration::TaskCancelRes = call_orch(
        &host,
        "task_cancel",
        serde_json::to_value(TaskCancelReq {
            task_id: "task-cancel".to_owned(),
            reason: Some("Stop".to_owned()),
        })
        .unwrap(),
    );
    assert_eq!(cancelled.task.work_state, WorkState::Cancelled);
    assert!(!cancelled.task.delivered);
    assert!(cancelled.task.finished_at_ms.is_some());
    assert!(run(store::load_pending_wakeups(&host, "parent-cancel"))
        .unwrap()
        .is_empty());
    let _: Value = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "_retry_pending_wakeups",
        json!({ "parent_session_id": "parent-cancel", "delay_ms": 0 }),
    ))
    .unwrap();
    assert_eq!(parent_run_count(&host, "parent-cancel"), 0);
}

#[test]
fn settled_children_are_coalesced_into_one_parent_continuation() {
    let host = FakeHost::default();
    host.running_sessions
        .lock()
        .unwrap()
        .push("parent-coal".to_owned());
    let first = settled_task("task-a", "parent-coal", "child-a", "Alpha", 2);
    let second = settled_task("task-b", "parent-coal", "child-b", "Beta", 3);
    run(store::save_task(&host, &first)).unwrap();
    run(store::save_task(&host, &second)).unwrap();
    run(tasks::notify_parent_of_settled(&host, &first, true));
    run(tasks::notify_parent_of_settled(&host, &second, true));
    assert_eq!(
        run(store::load_pending_wakeups(&host, "parent-coal"))
            .unwrap()
            .len(),
        2
    );
    host.running_sessions.lock().unwrap().clear();
    let _: Value = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "_retry_pending_wakeups",
        json!({ "parent_session_id": "parent-coal", "delay_ms": 0 }),
    ))
    .unwrap();
    assert_eq!(parent_run_count(&host, "parent-coal"), 1);
    let prompt = host
        .run_turns
        .lock()
        .unwrap()
        .iter()
        .find(|request| request.session_id == "parent-coal")
        .unwrap()
        .prompt
        .clone();
    assert!(prompt.contains("task-a"));
    assert!(prompt.contains("task-b"));
    assert!(prompt.contains("Alpha"));
    assert!(prompt.contains("Beta"));
    for task_id in ["task-a", "task-b"] {
        let stored = run(store::load_task(&host, task_id)).unwrap().unwrap();
        assert!(stored.delivered);
    }
    assert!(run(store::load_pending_wakeups(&host, "parent-coal"))
        .unwrap()
        .is_empty());
}

#[test]
fn duplicate_task_execution_is_prevented_by_claim() {
    let host = FakeHost::default();
    let task = sample_task("task-claim", "root-claim", "child-claim", 1);
    run(store::save_task(&host, &task)).unwrap();
    let first: Value = call_orch(
        &host,
        "_execute_task",
        json!({ "task_id": "task-claim", "spawned_async": true }),
    );
    assert_eq!(first["work_state"], json!("result_available"));
    let second: Value = call_orch(
        &host,
        "_execute_task",
        json!({ "task_id": "task-claim", "spawned_async": true }),
    );
    assert_eq!(second["work_state"], json!("result_available"));
    assert_eq!(parent_run_count(&host, "child-claim"), 1);
}

#[test]
fn recover_pending_respawns_only_unclaimed_working_tasks() {
    let host = FakeHost::default();
    *host.spawn_enabled.lock().unwrap() = true;
    let task = sample_task("task-recover", "root-recover", "child-recover", 1);
    run(store::save_task(&host, &task)).unwrap();
    let first: Value = call_orch(&host, "recover_pending", json!({}));
    assert_eq!(first["respawned"], json!(1));
    assert_eq!(host.spawn_calls.lock().unwrap().len(), 1);
    assert_eq!(host.spawn_calls.lock().unwrap()[0].1, "_execute_task");
    assert!(run(store::claim_task_execution(&host, "task-recover")).unwrap());
    let second: Value = call_orch(&host, "recover_pending", json!({}));
    assert_eq!(second["respawned"], json!(0));
    assert_eq!(host.spawn_calls.lock().unwrap().len(), 1);
}

#[test]
fn task_cancel_falls_back_to_projected_cloud_views_and_cancels_descendants() {
    let host = FakeHost::default();
    let child_view = TaskView {
        task_id: "task-cloud-1".to_owned(),
        parent_session_id: "root-cloud".to_owned(),
        child_session_id: "sub-cloud-1".to_owned(),
        title: "Cloud Child".to_owned(),
        work_state: WorkState::Working,
        provider_id: Some("openai".to_owned()),
        model: Some("gpt-5".to_owned()),
        reasoning_effort: None,
        summary: None,
        error: None,
        started_at_ms: Some(1_000),
        finished_at_ms: None,
        revision: 3,
    };
    let grand_view = TaskView {
        task_id: "task-cloud-2".to_owned(),
        parent_session_id: "sub-cloud-1".to_owned(),
        child_session_id: "sub-cloud-2".to_owned(),
        title: "Cloud Grandchild".to_owned(),
        work_state: WorkState::Working,
        provider_id: Some("openai".to_owned()),
        model: Some("gpt-5".to_owned()),
        reasoning_effort: None,
        summary: None,
        error: None,
        started_at_ms: Some(1_500),
        finished_at_ms: None,
        revision: 4,
    };
    run(store::project_task_view(&host, &child_view)).unwrap();
    run(store::project_task_view(&host, &grand_view)).unwrap();
    let res: Value = call_orch(
        &host,
        "task_cancel",
        json!({ "task_id": "task-cloud-1", "reason": "user stopped" }),
    );
    assert_eq!(res["task"]["work_state"], json!("cancelled"));
    assert_eq!(res["cancelled_descendants"], json!(1));
    let cancelled = host.cancelled.lock().unwrap().clone();
    assert_eq!(cancelled, vec!["sub-cloud-2", "sub-cloud-1"]);
}

#[test]
fn task_cancel_does_not_emit_duplicate_or_terminal_events() {
    let host = FakeHost::default();
    let task = sample_task("task-once", "parent-once", "child-once", 2);
    run(store::save_task(&host, &task)).unwrap();
    let _: Value = call_orch(&host, "task_cancel", json!({ "task_id": "task-once" }));
    let first_events = host
        .events
        .lock()
        .unwrap()
        .get("parent-once")
        .cloned()
        .unwrap_or_default();
    assert_eq!(first_events.len(), 1);
    let _: Value = call_orch(&host, "task_cancel", json!({ "task_id": "task-once" }));
    let second_events = host
        .events
        .lock()
        .unwrap()
        .get("parent-once")
        .cloned()
        .unwrap_or_default();
    assert_eq!(second_events.len(), 1);
}

#[test]
fn pending_wakeups_use_disjoint_keys_per_task_and_preserve_siblings() {
    let host = FakeHost::default();
    run(store::enqueue_pending_wakeup(&host, "parent:1", "task-1", 2)).unwrap();
    run(store::enqueue_pending_wakeup(&host, "parent:1", "task-2", 3)).unwrap();
    run(store::enqueue_pending_wakeup(&host, "parent:10", "task-3", 4)).unwrap();
    assert_eq!(
        run(store::list_pending_parents(&host)).unwrap(),
        vec!["parent:1".to_owned(), "parent:10".to_owned()]
    );
    run(store::remove_pending_wakeups(
        &host,
        "parent:1",
        &[("task-1".to_owned(), 2)],
    ))
    .unwrap();
    let remaining = run(store::load_pending_wakeups(&host, "parent:1")).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].task_id, "task-2");
    assert_eq!(
        run(store::load_pending_wakeups(&host, "parent:10"))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn pending_approval_keeps_task_working_until_resumed_outcome_arrives() {
    let host = FakeHost::default();
    host.pending_sessions
        .lock()
        .unwrap()
        .insert("sub-pending".to_owned());
    let task = sample_task("task-pending", "root-pending", "sub-pending", 1);
    run(store::save_task(&host, &task)).unwrap();
    let executed: Value = call_orch(
        &host,
        "_execute_task",
        json!({"task_id": "task-pending", "spawned_async": true}),
    );
    assert_eq!(executed["work_state"], json!("working"));
    let stored = run(store::load_task(&host, "task-pending"))
        .unwrap()
        .unwrap();
    assert_eq!(stored.work_state, WorkState::Working);
    assert!(stored.finished_at_ms.is_none());
    assert!(!stored.delivered);
    assert_eq!(parent_run_count(&host, "root-pending"), 0);
    assert!(
        run(store::load_pending_wakeups(&host, "root-pending"))
            .unwrap()
            .is_empty()
    );
    assert!(
        !run(store::is_task_executing(&host, "task-pending"))
            .unwrap()
    );
    set_phase_checkpoint(
        &host,
        "sub-pending",
        LoopPhase::Completed {
            answer: "approval resolved".to_owned(),
        },
    );
    run(tasks::sync_task_on_session_done(
        &host,
        "sub-pending",
        &json!({"session_id": "sub-pending"}),
    ));
    let stored = run(store::load_task(&host, "task-pending"))
        .unwrap()
        .unwrap();
    assert_eq!(stored.work_state, WorkState::ResultAvailable);
    assert_eq!(stored.summary.as_deref(), Some("approval resolved"));
    assert!(stored.finished_at_ms.is_some());
    assert!(stored.delivered);
    assert_eq!(parent_run_count(&host, "root-pending"), 1);
}

#[test]
fn child_wakeup_does_not_overwrite_parent_waiting_for_approval() {
    let host = FakeHost::default();
    set_phase_checkpoint(
        &host,
        "parent-wait",
        LoopPhase::PendingApproval {
            call_id: "call-parent".to_owned(),
            request_id: "req-parent".to_owned(),
        },
    );
    let task = settled_task("task-child", "parent-wait", "child-wait", "Child", 5);
    run(store::save_task(&host, &task)).unwrap();
    run(tasks::notify_parent_of_settled(&host, &task, true));
    assert_eq!(parent_run_count(&host, "parent-wait"), 0);
    assert_eq!(
        run(store::load_pending_wakeups(&host, "parent-wait"))
            .unwrap()
            .len(),
        1
    );
    set_phase_checkpoint(
        &host,
        "parent-wait",
        LoopPhase::Completed {
            answer: "approved".to_owned(),
        },
    );
    let _: Value = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "_retry_pending_wakeups",
        json!({"parent_session_id": "parent-wait", "delay_ms": 0}),
    ))
    .unwrap();
    assert_eq!(parent_run_count(&host, "parent-wait"), 1);
    let stored = run(store::load_task(&host, "task-child"))
        .unwrap()
        .unwrap();
    assert!(stored.delivered);
}

#[test]
fn followup_to_cancelled_subagent_is_rejected_without_dispatching() {
    let host = FakeHost::default();
    host.insert_session(SessionMeta {
        id: "sub-stop".to_owned(),
        title: "Stopped".to_owned(),
        title_source: Default::default(),
        parent_session_id: Some("root-stop".to_owned()),
        forked_from_seq: None,
        kind: SessionKind::Subagent,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 1,
    });
    let mut task = sample_task("task-stop", "root-stop", "sub-stop", 1);
    task.work_state = WorkState::Cancelled;
    run(store::save_task(&host, &task)).unwrap();
    let error = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "send_to_thread",
        serde_json::to_value(SendThreadReq {
            automation: None,
            thread_id: "sub-stop".to_owned(),
            message: "Try again".to_owned(),
            mode: ThreadSendMode::Auto,
            wait: true,
        })
        .unwrap(),
    ))
    .unwrap_err();
    assert_eq!(error.code, "thread_cancelled");
    assert_eq!(parent_run_count(&host, "sub-stop"), 0);
    let stored = run(store::load_task(&host, "task-stop")).unwrap().unwrap();
    assert_eq!(stored.work_state, WorkState::Cancelled);
}

#[test]
fn failed_followup_marks_task_failed_and_notifies_parent() {
    let host = FakeHost::default();
    host.insert_session(SessionMeta {
        id: "sub-boom".to_owned(),
        title: "Boom".to_owned(),
        title_source: Default::default(),
        parent_session_id: Some("root-boom".to_owned()),
        forked_from_seq: None,
        kind: SessionKind::Subagent,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 1,
    });
    let task = settled_task("task-boom", "root-boom", "sub-boom", "Boom", 5);
    let mut delivered = task.clone();
    delivered.delivered = true;
    run(store::save_task(&host, &delivered)).unwrap();
    host.provider_fail_sessions
        .lock()
        .unwrap()
        .insert("sub-boom".to_owned());
    let before = parent_run_count(&host, "root-boom");
    let error = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "send_to_thread",
        serde_json::to_value(SendThreadReq {
            automation: None,
            thread_id: "sub-boom".to_owned(),
            message: "Please retry".to_owned(),
            mode: ThreadSendMode::Auto,
            wait: true,
        })
        .unwrap(),
    ))
    .unwrap_err();
    assert_eq!(error.code, "provider_error");
    let stored = run(store::load_task(&host, "task-boom")).unwrap().unwrap();
    assert_eq!(stored.work_state, WorkState::Failed);
    assert!(stored.error.unwrap().contains("Provider request failed"));
    assert!(stored.delivered);
    assert_eq!(parent_run_count(&host, "root-boom"), before + 1);
    assert!(run(store::load_pending_wakeups(&host, "root-boom"))
        .unwrap()
        .is_empty());
}

#[test]
fn busy_followup_leaves_running_task_working_and_keeps_owner_guard() {
    let host = FakeHost::default();
    host.insert_session(SessionMeta {
        id: "sub-busy".to_owned(),
        title: "Busy".to_owned(),
        title_source: Default::default(),
        parent_session_id: Some("root-busy".to_owned()),
        forked_from_seq: None,
        kind: SessionKind::Subagent,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 1,
    });
    let mut task = sample_task("task-busy", "root-busy", "sub-busy", 1);
    task.summary = Some("live".to_owned());
    run(store::save_task(&host, &task)).unwrap();
    run(store::set_task_executing(&host, "task-busy", true)).unwrap();
    let error = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "send_to_thread",
        serde_json::to_value(SendThreadReq {
            automation: None,
            thread_id: "sub-busy".to_owned(),
            message: "Interrupt".to_owned(),
            mode: ThreadSendMode::Auto,
            wait: true,
        })
        .unwrap(),
    ))
    .unwrap_err();
    assert_eq!(error.code, "turn_busy");
    let stored = run(store::load_task(&host, "task-busy")).unwrap().unwrap();
    assert_eq!(stored.work_state, WorkState::Working);
    assert_eq!(stored.summary.as_deref(), Some("live"));
    assert!(run(store::is_task_executing(&host, "task-busy"))
        .unwrap());
    assert_eq!(parent_run_count(&host, "root-busy"), 0);
}

#[test]
fn sync_followup_from_parent_marks_delivered_without_duplicate_wakeup() {
    let host = FakeHost::default();
    host.insert_session(SessionMeta {
        id: "sub-sync".to_owned(),
        title: "Sync".to_owned(),
        title_source: Default::default(),
        parent_session_id: Some("root-sync".to_owned()),
        forked_from_seq: None,
        kind: SessionKind::Subagent,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 1,
    });
    let task = settled_task("task-sync", "root-sync", "sub-sync", "Sync", 5);
    run(store::save_task(&host, &task)).unwrap();
    host.running_sessions
        .lock()
        .unwrap()
        .push("root-sync".to_owned());
    let out: Value = call_orch(
        &host,
        "invoke_tool",
        serde_json::to_value(InvokeToolReq {
            session_id: "root-sync".to_owned(),
            tool_name: "send_to_thread".to_owned(),
            arguments: json!({
                "thread_id": "sub-sync",
                "message": "Finish synchronously",
                "mode": "auto",
                "wait": true
            }),
            invocation: None,
        })
        .unwrap(),
    );
    assert_eq!(out["ok"], json!(true));
    let stored = run(store::load_task(&host, "task-sync")).unwrap().unwrap();
    assert!(stored.delivered);
    assert!(run(store::load_pending_wakeups(&host, "root-sync"))
        .unwrap()
        .is_empty());
    assert_eq!(parent_run_count(&host, "root-sync"), 0);
}

#[test]
fn failed_async_preflight_resolution_leaves_settled_task_unchanged() {
    let host = FakeHost::default();
    host.insert_session(SessionMeta {
        id: "sub-preflight".to_owned(),
        title: "Preflight".to_owned(),
        title_source: Default::default(),
        parent_session_id: Some("root-preflight".to_owned()),
        forked_from_seq: None,
        kind: SessionKind::Subagent,
        archived: false,
        created_at_ms: 1,
        updated_at_ms: 1,
    });
    *host.provider_state.lock().unwrap() = Some(wave_provider_state());
    *host.providers_unready.lock().unwrap() = true;
    *host.spawn_enabled.lock().unwrap() = true;
    let mut task = settled_task("task-preflight", "root-preflight", "sub-preflight", "Preflight", 5);
    task.delivered = true;
    run(store::save_task(&host, &task)).unwrap();
    let error = run(api::dispatch(
        &host,
        services::ORCHESTRATION,
        "send_to_thread",
        serde_json::to_value(SendThreadReq {
            automation: None,
            thread_id: "sub-preflight".to_owned(),
            message: "Run async".to_owned(),
            mode: ThreadSendMode::Auto,
            wait: false,
        })
        .unwrap(),
    ))
    .unwrap_err();
    assert_eq!(error.code, "provider_not_ready");
    assert!(host.spawn_calls.lock().unwrap().is_empty());
    let stored = run(store::load_task(&host, "task-preflight"))
        .unwrap()
        .unwrap();
    assert_eq!(stored.work_state, WorkState::ResultAvailable);
    assert!(stored.delivered);
    assert_eq!(stored.summary.as_deref(), Some("done task-preflight"));
    assert!(stored.finished_at_ms.is_some());
}
