#[path = "common/agent.rs"]
mod agent;
mod common;

use std::error::Error;
use std::path::Path;
use std::sync::Arc;

use nacho_contracts::agent::{LoopPhase, ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::services;
use nacho_contracts::session::{
    CreateSessionReq, ForkSessionReq, GetEventsReq, GetEventsRes, SessionMeta,
};
use nacho_contracts::workspace::{ReadFileReq, ReadFileRes};
use nacho_host_local::{
    LocalHttpPlugin, LocalWasmExecPlugin, SqliteStoragePlugin, WasmtimeLoader,
};
use nacho_kernel::{Kernel, Payload, PluginState};

async fn boot_kernel_with_db(
    db_path: &Path,
    plugins: &agent::WasmPlugins,
) -> Result<Kernel, Box<dyn Error>> {
    let loader = Arc::new(WasmtimeLoader::new(tokio::runtime::Handle::current())?);
    let kernel = Kernel::with_loader(loader);

    kernel
        .load_bytes(&plugins.durable_loop, Payload::empty())
        .await?;
    kernel
        .load_bytes(&plugins.codemode, Payload::empty())
        .await?;
    kernel.load_bytes(&plugins.llm, Payload::empty()).await?;
    kernel
        .load_bytes(&plugins.session_log, Payload::empty())
        .await?;

    let pre = kernel.status();
    assert!(pre.active_services.is_empty());

    let storage = SqliteStoragePlugin::open(db_path)?;
    kernel
        .register_plugin(Arc::new(storage), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(LocalHttpPlugin::new()), Payload::empty())
        .await?;
    kernel
        .register_plugin(Arc::new(LocalWasmExecPlugin::new()), Payload::empty())
        .await?;

    let post = kernel.status();
    assert!(post.plugins.iter().all(|p| p.state == PluginState::Active));
    Ok(kernel)
}

fn mock_model() -> ModelConfig {
    ModelConfig {
        provider: "mock".into(),
        model: "mock-v1".into(),
        base_url: None,
        api_key: None,
        max_tokens: None,
        reasoning_effort: None,
        reasoning_effort_value: None,
        service_tier: None,
        account_id: None,
        permission_mode: None,
    }
}

async fn call_json<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    req: &Req,
) -> Result<Res, Box<dyn Error>> {
    let out = kernel
        .call_service(service, method, Payload::json(req)?)
        .await?;
    Ok(out.parse_json()?)
}

async fn verify_workspace_and_fork(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let file: ReadFileRes = call_json(
        kernel,
        services::WORKSPACE,
        "read_file",
        &ReadFileReq {
            session_id: "s1".into(),
            path: "hello.txt".into(),
        },
    )
    .await?;
    assert_eq!(file.content.as_deref(), Some("Hello from Nacho!"));

    let forked: SessionMeta = call_json(
        kernel,
        services::SESSION,
        "fork_session",
        &ForkSessionReq {
            source_session_id: "s1".into(),
            new_session_id: "s1-fork".into(),
            title: "Forked".into(),
            up_to_seq: Some(2),
        },
    )
    .await?;
    assert_eq!(forked.parent_session_id.as_deref(), Some("s1"));

    let events: GetEventsRes = call_json(
        kernel,
        services::SESSION,
        "get_events",
        &GetEventsReq {
            session_id: "s1-fork".into(),
            after_seq: 0,
            limit: None,
        },
    )
    .await?;
    assert_eq!(events.events.len(), 2);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn durable_loop_survives_full_kernel_restart_and_hot_swap() -> Result<(), Box<dyn Error>> {
    let plugins = agent::build_plugins()?;
    let db_path = std::env::temp_dir().join(format!("nacho_e2e_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);

    let kernel_a = boot_kernel_with_db(&db_path, &plugins).await?;
    let _: SessionMeta = call_json(
        &kernel_a,
        services::SESSION,
        "create_session",
        &CreateSessionReq {
            id: "s1".into(),
            title: "Crash Recovery".into(),
        },
    )
    .await?;

    let paused: TurnRes = call_json(
        &kernel_a,
        services::LOOP,
        "run_turn",
        &RunTurnReq {
            queue_if_busy: false,
            automation: None,
            agent: None,
            session_id: "s1".into(),
            prompt: "Create hello.txt".into(),
            audio: Vec::new(),
            images: Vec::new(),
            attachments: Vec::new(),
            model_config: mock_model(),
            max_steps: 8,
            step_budget: Some(1),
            supports_audio: None,
            supports_vision: None,
            context_window: None,
        },
    )
    .await?;
    assert!(matches!(paused.phase, LoopPhase::PendingExec { .. }));

    drop(kernel_a);

    let kernel_b = boot_kernel_with_db(&db_path, &plugins).await?;
    let completed: TurnRes = call_json(
        &kernel_b,
        services::LOOP,
        "resume",
        &ResumeReq {
            session_id: "s1".into(),
            step_budget: None,
        },
    )
    .await?;
    assert!(matches!(completed.phase, LoopPhase::Completed { .. }));

    let instance = kernel_b.load_instance_bytes(&plugins.durable_loop)?;
    kernel_b
        .replace_batch(vec![instance], Arc::new(()), async { Ok(()) }, || Ok(()))
        .await?;
    verify_workspace_and_fork(&kernel_b).await?;

    let _ = std::fs::remove_file(&db_path);
    Ok(())
}
