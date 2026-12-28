use super::*;
use nacho_contracts::agent::LoopCheckpoint;
use nacho_contracts::orchestration::DelegateTaskRes;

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
        stop: None,
        pre_model_step: None,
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
            service_tier: None,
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
        active_service_tier: None,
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

#[test]
fn provider_clamped_permission_elevation_is_rejected() {
    let host = FakeHost::with_executor();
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
fn provider_discovery_failure_is_not_an_empty_catalog() {
    let err = run(api::dispatch(
        &FakeHost::default(),
        services::ORCHESTRATION,
        "orchestrator_capabilities",
        json!({}),
    ))
    .unwrap_err();
    assert_eq!(err.code, "service_not_found");
}

#[test]
fn isolation_modes_match_runtime_validation() {
    use WorkspaceIsolation::{Sandbox, Worktree};
    for (runtime, allowed, denied, error) in [
        ("local", Worktree, Sandbox, "sandbox_unsupported_runtime"),
        (
            "cloudflare",
            Sandbox,
            Worktree,
            "worktree_unsupported_runtime",
        ),
    ] {
        let host = FakeHost::default();
        *host.provider_state.lock().unwrap() = Some(wave_provider_state());
        install_runtimes(&host, &[runtime], runtime);
        let caps: Value = call_orch(&host, "orchestrator_capabilities", json!({}));
        assert_eq!(caps["isolation_modes"], json!(["shared", allowed]));
        assert!(crate::runtime::validate_isolation(allowed, Some(runtime)).is_ok());
        let err = crate::runtime::validate_isolation(denied, Some(runtime)).unwrap_err();
        assert_eq!(err.code, error);
    }
}

fn sandbox_task(host: &FakeHost) -> nacho_contracts::orchestration::DelegatedTask {
    *host.provider_state.lock().unwrap() = Some(wave_provider_state());
    install_runtimes(host, &["cloudflare"], "cloudflare");
    let mut req = base_delegate("parent");
    req.isolation = WorkspaceIsolation::Sandbox;
    delegate(host, req).unwrap().task
}

#[test]
fn sandbox_owns_workspace_but_retains_parent_task_lineage() {
    let host = FakeHost::with_executor();
    let task = sandbox_task(&host);
    let child = &task.child_session_id;
    assert_eq!(
        run(crate::store::resolve_workspace_root(&host, child)).unwrap(),
        *child
    );
    assert_eq!(
        *host.sandbox_calls.lock().unwrap(),
        vec![(
            "bootstrap_sandbox_workspace".into(),
            json!({"parent_session_id":"parent","child_session_id":child})
        )]
    );
    let nested = delegate(&host, base_delegate(child)).unwrap().task;
    assert_eq!(
        run(crate::store::resolve_workspace_root(
            &host,
            &nested.child_session_id
        ))
        .unwrap(),
        *child
    );
    let views: Value = call_orch(
        &host,
        "list_task_views",
        json!({"root_session_id":"parent"}),
    );
    assert_eq!(views["tasks"].as_array().unwrap().len(), 2);
}

#[test]
fn sandbox_sleeps_only_after_children_finish() {
    let host = FakeHost::with_executor();
    let task = sandbox_task(&host);
    let nested = delegate(&host, base_delegate(&task.child_session_id))
        .unwrap()
        .task;
    host.sandbox_calls.lock().unwrap().clear();
    run(crate::tasks::sync_task_on_session_done(
        &host,
        &task.child_session_id,
        &json!({"answer":"ok"}),
    ));
    let status = || call_orch::<_, Value>(&host, "task_status", json!({"task_id":task.task_id}));
    assert_eq!(status()["task"]["work_state"], "waiting_for_children");
    let _: Value = call_orch(&host, "task_cancel", json!({"task_id":nested.task_id}));
    assert!(host.sandbox_calls.lock().unwrap().is_empty());
    assert_eq!(status()["task"]["work_state"], "result_available");
    assert_eq!(
        *host.sandbox_calls.lock().unwrap(),
        vec![(
            "sleep_compute".into(),
            json!({"session_id":task.child_session_id})
        )]
    );
}

#[test]
fn sandbox_sleeps_on_success_failure_and_cancellation() {
    for outcome in ["success", "failure", "cancel"] {
        let host = FakeHost::with_executor();
        let task = sandbox_task(&host);
        let child = &task.child_session_id;
        host.sandbox_calls.lock().unwrap().clear();
        match outcome {
            "success" => run(crate::tasks::sync_task_on_session_done(
                &host,
                child,
                &json!({"answer":"ok"}),
            )),
            "failure" => run(crate::tasks::sync_task_on_turn_error(
                &host,
                child,
                &HostError::new("test", "failed"),
                Some(task.updated_seq),
            )),
            _ => {
                let _: Value = call_orch(&host, "task_cancel", json!({"task_id":task.task_id}));
            }
        }
        assert_eq!(
            *host.sandbox_calls.lock().unwrap(),
            vec![("sleep_compute".into(), json!({"session_id":child}))]
        );
    }
}

#[test]
fn local_isolation_never_sleeps_compute() {
    let host = FakeHost::default();
    for isolation in [WorkspaceIsolation::Shared, WorkspaceIsolation::Worktree] {
        run(crate::runtime::cleanup_sandbox(&host, isolation, "child"));
    }
    assert!(host.sandbox_calls.lock().unwrap().is_empty());
}
