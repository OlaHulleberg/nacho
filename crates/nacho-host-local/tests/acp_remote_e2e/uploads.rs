use super::*;
use axum::{Json, Router, routing::post};
use base64::Engine as _;
use nacho_contracts::acp_remote::AcpProxyTurnReq;
use nacho_contracts::file_store::AttachmentRef;

const REMOTE: &str = "test.remote.images";
const SERVICE: &str = "service.test.remote.images";

struct Worker(Kernel);

impl PluginInstance for Worker {
    fn describe(&self) -> Manifest {
        Manifest {
            id: REMOTE.into(),
            version: "1".into(),
            provides: vec![SERVICE.into()],
            requires: vec![],
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(SERVICE)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move { self.0.call_service(services::LOOP, method, input).await })
    }
}

async fn connect(sender: &Kernel, worker: Kernel) -> Result<(), Box<dyn Error>> {
    sender
        .register_plugin(Arc::new(Worker(worker)), Payload::empty())
        .await?;
    let _: Value = call_json(
        sender,
        services::RUNTIMES,
        "register",
        &json!({"target": {
            "id":REMOTE, "plugin_id":REMOTE, "service":SERVICE,
            "label":"Remote", "icon":"cloud", "description":"Independent worker"
        }}),
    )
    .await?;
    let _: Value = call_json(
        sender,
        services::RUNTIMES,
        "set_default",
        &json!({"runtime_id": REMOTE}),
    )
    .await?;
    Ok(())
}

fn recording_proxy(tx: tokio::sync::mpsc::UnboundedSender<AcpProxyTurnReq>) -> Router {
    Router::new().route(
        "/v1/turns/stream",
        post(move |Json(turn): Json<AcpProxyTurnReq>| async move {
            let _ = tx.send(turn);
            (
                [("content-type", "text/event-stream")],
                "data: {\"type\":\"done\",\"answer\":\"ok\"}\n\n",
            )
        }),
    )
}

#[tokio::test]
async fn remote_upload_reaches_every_acp_harness_as_image_bytes() -> Result<(), Box<dyn Error>> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let addr = spawn_router(recording_proxy(tx)).await?;
    let (worker, _, _) = setup_e2e_acp_kernel(addr).await?;
    let (sender, _) = boot_full_kernel(None).await?;
    let harnesses = ["codex", "claude", "opencode", "vibe"];
    for id in harnesses {
        let _: Value = call_json(
            &worker,
            services::SESSION,
            "create_session",
            &json!({"id":id}),
        )
        .await?;
    }
    connect(&sender, worker).await?;
    let png = base64::engine::general_purpose::STANDARD
        .encode(include_bytes!("../../../../assets/nacho-logo.png"));
    let file: AttachmentRef = call_json(
        &sender,
        services::FILE_STORE,
        "put",
        &json!({"scope_id":"default","name":"logo.png","mime_type":"image/png","bytes_base64":png}),
    )
    .await?;
    for id in harnesses {
        let turn: TurnRes = call_json(
            &sender,
            services::RUNTIMES,
            "run_turn",
            &json!({
                "session_id":id, "prompt":"What is in this image?", "attachments":[file],
                "model_config":{"provider":format!("acp:{id}"),"model":id},
                "supports_vision":true
            }),
        )
        .await?;
        assert!(
            matches!(turn.phase, LoopPhase::Completed { .. }),
            "{turn:?}"
        );
        let received = rx.try_recv()?;
        assert_eq!(received.harness.id, id);
        assert_eq!(received.prompt, "What is in this image?");
        assert_eq!(received.images.len(), 1);
        assert_eq!(received.images[0].id, file.id);
        assert_eq!(received.images[0].mime_type, "image/png");
        assert_eq!(received.images[0].data_base64, png);
    }
    let _: Value = call_json(
        &sender,
        services::FILE_STORE,
        "delete",
        &json!({"id":file.id}),
    )
    .await?;
    Ok(())
}
