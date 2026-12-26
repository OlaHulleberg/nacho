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
