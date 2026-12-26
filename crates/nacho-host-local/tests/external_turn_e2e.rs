#[path = "common/agent.rs"]
mod agent;
mod common;

use std::error::Error;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nacho_contracts::agent::{
    ClearReq, ClearRes, ExternalTurnReq, ExternalTurnRes, LoopCheckpoint, LoopPhase,
    PreTurnPayload, ResumeReq, RunTurnReq, TurnRes,
};
use nacho_contracts::llm::{ChatMessage, ModelConfig};
use nacho_contracts::session::{
    CheckpointSaveReq, CreateSessionReq, GetEventsReq, GetEventsRes, SessionMeta,
};
use nacho_contracts::{services, topics};
use nacho_host_local::{
    LocalHttpPlugin, LocalWasmExecPlugin, SqliteStoragePlugin, WasmtimeLoader,
    boot_full_kernel_with_options,
};
use nacho_kernel::{
    BoxFuture, Context, InterceptOutcome, Kernel, KernelError, Manifest, Payload, PluginInstance,
    PluginState,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

const EXT_PLUGIN_ID: &str = "test.external-loop";
const EXT_SERVICE: &str = "service.test.external_loop";
const EXT_ACCOUNT: &str = "ext-acct";

struct FakeExternalLoop {
    reply: Mutex<Result<String, (String, String)>>,
    requests: Mutex<Vec<ExternalTurnReq>>,
    done_events: Mutex<Vec<Value>>,
    cancel_events: Mutex<Vec<Value>>,
    hold: AtomicBool,
    started: Notify,
    cancelled: Notify,
    complete_after_steer: Option<Notify>,
    steers: Mutex<Vec<Value>>,
}

impl FakeExternalLoop {
    fn answering(answer: &str) -> Self {
        Self {
            reply: Mutex::new(Ok(answer.to_owned())),
            requests: Mutex::default(),
            done_events: Mutex::default(),
            cancel_events: Mutex::default(),
            hold: AtomicBool::new(false),
            started: Notify::new(),
            cancelled: Notify::new(),
            complete_after_steer: None,
            steers: Mutex::default(),
        }
    }

    fn holding(answer: &str) -> Self {
        let plugin = Self::answering(answer);
        plugin.hold.store(true, Ordering::Relaxed);
        plugin
    }

    fn set_answer(&self, answer: &str) {
        *self.reply.lock().unwrap_or_else(|err| err.into_inner()) = Ok(answer.to_owned());
    }

    fn set_error(&self, code: &str, message: &str) {
        *self.reply.lock().unwrap_or_else(|err| err.into_inner()) =
            Err((code.to_owned(), message.to_owned()));
    }

    fn take_requests(&self) -> Vec<ExternalTurnReq> {
        std::mem::take(&mut *self.requests.lock().unwrap_or_else(|err| err.into_inner()))
    }

    fn take_done(&self) -> Vec<Value> {
        std::mem::take(&mut *self.done_events.lock().unwrap_or_else(|err| err.into_inner()))
    }
}

impl PluginInstance for FakeExternalLoop {
    fn describe(&self) -> Manifest {
        Manifest {
            id: EXT_PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![EXT_SERVICE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(EXT_SERVICE)?;
            ctx.intercept(topics::AGENT_PRE_TURN, 10)?;
            ctx.subscribe(topics::AGENT_DONE)?;
            ctx.subscribe(topics::AGENT_CANCEL_REQUESTED)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if method == "steer_external_turn" {
                self.steers
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .push(input.parse_json()?);
                return Payload::json(&json!({"accepted":true}));
            }
            if method != "run_external_turn" {
                return Err(KernelError::plugin("unknown_method", method));
            }
            let req: ExternalTurnReq = input.parse_json()?;
            self.requests
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .push(req);
            if self.hold.load(Ordering::Relaxed) {
                self.started.notify_one();
                match &self.complete_after_steer {
                    Some(release) => release.notified().await,
                    None => self.cancelled.notified().await,
                }
            }
            let reply = self
                .reply
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .clone();
            match reply {
                Ok(answer) => Payload::json(&ExternalTurnRes {
                    stop: None,
                    answer,
                    prompt_tokens: None,
                    context_window: None,
                }),
                Err((code, message)) => Err(KernelError::plugin(code, message)),
            }
        })
    }

    fn on_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<InterceptOutcome, KernelError>> {
        Box::pin(async move {
            if topic != topics::AGENT_PRE_TURN {
                return Ok(InterceptOutcome::Pass(data));
            }
            let mut payload: PreTurnPayload = data.parse_json()?;
            if payload.model_config.provider == "external" {
                payload.model_config.account_id = Some(EXT_ACCOUNT.to_owned());
                payload.external_loop_service = Some(EXT_SERVICE.to_owned());
            }
            Ok(InterceptOutcome::Pass(Payload::json(&payload)?))
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            let value: Value = data.parse_json()?;
            if topic == topics::AGENT_DONE {
                self.done_events
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .push(value);
            } else if topic == topics::AGENT_CANCEL_REQUESTED {
                self.cancel_events
                    .lock()
                    .unwrap_or_else(|err| err.into_inner())
                    .push(value);
                self.cancelled.notify_one();
            }
            Ok(())
        })
    }
}

async fn boot_wasm_kernel(
    db_path: &Path,
    plugins: &agent::WasmPlugins,
    external: Arc<FakeExternalLoop>,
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
    kernel.register_plugin(external, Payload::empty()).await?;
    assert!(
        kernel
            .status()
            .plugins
            .iter()
            .all(|plugin| plugin.state == PluginState::Active)
    );
    Ok(kernel)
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

fn external_model() -> ModelConfig {
    ModelConfig {
        provider: "external".into(),
        model: "ext-v1".into(),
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

fn turn_req(session_id: &str, prompt: &str) -> RunTurnReq {
    RunTurnReq {
        queue_if_busy: false,
        automation: None,
        agent: None,
        session_id: session_id.into(),
        prompt: prompt.into(),
        audio: Vec::new(),
        images: Vec::new(),
        attachments: Vec::new(),
        model_config: external_model(),
        max_steps: 4,
        step_budget: None,
        supports_audio: None,
        supports_vision: None,
        context_window: None,
    }
}

async fn create_session(kernel: &Kernel, id: &str) -> Result<(), Box<dyn Error>> {
    let _: SessionMeta = call_json(
        kernel,
        services::SESSION,
        "create_session",
        &CreateSessionReq {
            id: id.into(),
            title: id.into(),
        },
    )
    .await?;
    Ok(())
}

async fn run_external_turn(
    kernel: &Kernel,
    session_id: &str,
    prompt: &str,
) -> Result<TurnRes, Box<dyn Error>> {
    call_json(kernel, services::LOOP, "run_turn", &turn_req(session_id, prompt)).await
}

async fn verify_success_and_clear(
    kernel: &Kernel,
    ext: &FakeExternalLoop,
) -> Result<(), Box<dyn Error>> {
    create_session(kernel, "ext-ok").await?;
    let first = run_external_turn(kernel, "ext-ok", "hello").await?;
    assert_eq!(
        first.phase,
        LoopPhase::Completed {
            answer: "external ok".into()
        }
    );
    let _ = run_external_turn(kernel, "ext-ok", "follow up").await?;
    let cleared: ClearRes = call_json(
        kernel,
        services::LOOP,
        "clear",
        &ClearReq {
            session_id: "ext-ok".into(),
        },
    )
    .await?;
    assert!(cleared.cleared);
    let _ = run_external_turn(kernel, "ext-ok", "after clear").await?;
    let reqs = ext.take_requests();
    let flags: Vec<bool> = reqs.iter().map(|req| req.fresh).collect();
    let has_system: Vec<bool> = reqs.iter().map(|req| req.system_prompt.is_some()).collect();
    assert_eq!(flags, vec![true, false, true]);
    assert_eq!(has_system, vec![true, false, true]);

    let events: GetEventsRes = call_json(
        kernel,
        services::SESSION,
        "get_events",
        &GetEventsReq {
            session_id: "ext-ok".into(),
            after_seq: 0,
            limit: None,
        },
    )
    .await?;
    assert!(events.events.iter().any(|ev| ev.kind == "user_message"));
    assert!(events.events.iter().any(|ev| {
        ev.kind == "assistant_message" && ev.payload["content"] == json!("external ok")
    }));
    assert!(
        ext.take_done()
            .iter()
            .any(|ev| ev["answer"] == json!("external ok"))
    );
    Ok(())
}

async fn verify_failure_and_interrupted_seed(
    kernel: &Kernel,
    ext: &FakeExternalLoop,
) -> Result<(), Box<dyn Error>> {
    create_session(kernel, "ext-fail").await?;
    ext.take_done();
    ext.set_error("auth_expired", "token expired");
    let failed: TurnRes = call_json(
        kernel,
        services::LOOP,
        "run_turn",
        &turn_req("ext-fail", "fail me"),
    )
    .await?;
    assert_eq!(
        failed.phase,
        LoopPhase::Failed {
            error: "token expired".into()
        }
    );
    let done = ext.take_done();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["error_code"], json!("auth_expired"));
    assert_eq!(done[0]["account_id"], json!(EXT_ACCOUNT));

    create_session(kernel, "ext-crash").await?;
    let interrupted = LoopCheckpoint {
        stop: None,
        pre_model_step: None,
        session_id: "ext-crash".into(),
        turn_id: 1,
        step: 0,
        max_steps: 4,
        phase: LoopPhase::PendingExternal {
            service: EXT_SERVICE.into(),
        },
        messages: vec![ChatMessage {
            role: "user".into(),
            content: "interrupted prompt".into(),
            audio: Vec::new(),
            images: Vec::new(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }],
        drop_on_compaction_indices: Vec::new(),
        model_config: external_model(),
        supports_audio: None,
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    };
    kernel
        .call_service(
            services::SESSION,
            "save_checkpoint",
            Payload::json(&CheckpointSaveReq {
                session_id: "ext-crash".into(),
                checkpoint: serde_json::to_value(&interrupted)?,
            })?,
        )
        .await?;
    Ok(())
}

async fn verify_restart_resume_and_recovery(
    kernel: &Kernel,
    ext: &FakeExternalLoop,
) -> Result<(), Box<dyn Error>> {
    let resumed: TurnRes = call_json(
        kernel,
        services::LOOP,
        "resume",
        &ResumeReq {
            session_id: "ext-crash".into(),
            step_budget: None,
        },
    )
    .await?;
    assert_eq!(
        resumed.phase,
        LoopPhase::Failed {
            error: "external turn interrupted and cannot be resumed".into()
        }
    );
    assert_eq!(resumed.steps_executed, 0);
    assert!(ext.take_requests().is_empty());
    assert_eq!(
        ext.take_done()[0]["error_code"],
        json!("external_turn_interrupted")
    );

    let cleared: ClearRes = call_json(
        kernel,
        services::LOOP,
        "clear",
        &ClearReq {
            session_id: "ext-crash".into(),
        },
    )
    .await?;
    assert!(cleared.cleared);
    ext.set_answer("recovered");
    let fresh: TurnRes = call_json(
        kernel,
        services::LOOP,
        "run_turn",
        &turn_req("ext-crash", "start again"),
    )
    .await?;
    assert_eq!(
        fresh.phase,
        LoopPhase::Completed {
            answer: "recovered".into()
        }
    );
    assert_eq!(ext.take_requests().len(), 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_external_turn_lifecycle_failure_restart_and_clear() -> Result<(), Box<dyn Error>> {
    let plugins = agent::build_plugins()?;
    let db_path = std::env::temp_dir().join(format!("nacho_ext_e2e_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);

    let ext_a = Arc::new(FakeExternalLoop::answering("external ok"));
    let kernel_a = boot_wasm_kernel(&db_path, &plugins, ext_a.clone()).await?;
    verify_success_and_clear(&kernel_a, &ext_a).await?;
    verify_failure_and_interrupted_seed(&kernel_a, &ext_a).await?;
    drop(kernel_a);

    let ext_b = Arc::new(FakeExternalLoop::answering("recovered"));
    let kernel_b = boot_wasm_kernel(&db_path, &plugins, ext_b.clone()).await?;
    verify_restart_resume_and_recovery(&kernel_b, &ext_b).await?;

    let _ = std::fs::remove_file(&db_path);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn wasm_registry_keeps_audio_for_history_and_external_turn() -> Result<(), Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel_with_options(None, true).await?;
    let ext = Arc::new(FakeExternalLoop::answering("heard"));
    kernel
        .register_plugin(ext.clone(), Payload::empty())
        .await?;
    let bytes = common::build_wasm("plugins/runtime-registry")?;
    let registry = kernel.load_instance_bytes(&bytes)?;
    kernel
        .reload_plugin("nacho.runtime.registry", registry, None)
        .await?;

    create_session(&kernel, "ext-voice").await?;
    let mut req = turn_req("ext-voice", "");
    req.supports_audio = Some(true);
    req.supports_vision = Some(false);
    req.audio.push(nacho_contracts::llm::AudioAttachment {
        id: "voice".into(),
        name: "Voice message".into(),
        mime_type: "audio/wav".into(),
        size_bytes: 46,
        duration_ms: 1,
        data_base64: "UklGRiYAAABXQVZFZm10IBAAAAABAAEAgD4AAAB9AAACABAAZGF0YQIAAAAAAA==".into(),
    });
    let _: TurnRes = call_json(&kernel, services::RUNTIMES, "run_turn", &req).await?;
    let requests = ext.take_requests();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].prompt.is_empty());
    assert_eq!(requests[0].audio, req.audio);

    let events: GetEventsRes = call_json(
        &kernel,
        services::SESSION,
        "get_events",
        &json!({"session_id": req.session_id}),
    )
    .await?;
    assert!(events.events.iter().any(|event| {
        event.kind == "user_message" && event.payload["audio"] == json!(req.audio)
    }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn unconfirmed_steer_drains_as_the_next_turn() -> Result<(), Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel_with_options(None, true).await?;
    let ext = Arc::new(FakeExternalLoop {
        complete_after_steer: Some(Notify::new()),
        ..FakeExternalLoop::holding("answer")
    });
    kernel
        .register_plugin(ext.clone(), Payload::empty())
        .await?;
    let sid = "unconfirmed";
    create_session(&kernel, sid).await?;
    let req = turn_req(sid, "original");
    let run = call_json::<_, TurnRes>(&kernel, services::RUNTIMES, "run_turn", &req);
    let controls = async {
        ext.started.notified().await;
        ext.hold.store(false, Ordering::Relaxed);
        let input = json!({"session_id":sid,
            "op":{"op":"add","mode":"steer","content":"redirect"}
        });
        let result: Value =
            call_json(&kernel, services::RUNTIMES, "followups_apply", &input).await?;
        assert_eq!(result["items"][0]["mode"], "steer");
        ext.complete_after_steer
            .as_ref()
            .ok_or("release")?
            .notify_one();
        Ok::<(), Box<dyn Error>>(())
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::try_join!(run, controls)
    })
    .await??;
    let requests = ext.take_requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].prompt, "redirect");
    let queue: Value = call_json(
        &kernel,
        services::RUNTIMES,
        "followups_read",
        &json!({"session_id":sid}),
    )
    .await?;
    assert_eq!(queue["items"], json!([]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn idle_queue_starts_an_external_turn_without_another_request() -> Result<(), Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel_with_options(None, true).await?;
    let ext = Arc::new(FakeExternalLoop::answering("answer"));
    kernel.register_plugin(ext.clone(), Payload::empty()).await?;
    let sid = "idle-queue";
    create_session(&kernel, sid).await?;
    run_external_turn(&kernel, sid, "original").await?;
    ext.hold.store(true, Ordering::Relaxed);
    let input = json!({"session_id":sid,"op":{"op":"add","mode":"queue","content":"next"}});
    let _: Value = call_json(&kernel, services::LOOP, "followups_apply", &input).await?;
    tokio::time::timeout(std::time::Duration::from_secs(5), ext.started.notified()).await?;
    ext.cancelled.notify_one();
    assert_eq!(ext.take_requests()[1].prompt, "next");
    Ok(())
}
