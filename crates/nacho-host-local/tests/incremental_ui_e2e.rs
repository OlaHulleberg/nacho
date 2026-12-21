use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::http::StatusCode;
use nacho_contracts::services;
use nacho_contracts::session::{AppendEventReq, CreateSessionReq};
use nacho_contracts::storage::KvPutReq;
use nacho_contracts::timer::CancelOwnerTimersReq;
use nacho_contracts::topics;
use nacho_contracts::ui::{
    UiActionReq, UiNode, UiPatchOp, UiSlotUpdatedEvent, UiSnapshot, UiSurface, UiTone, UiUpdateReq,
    UiUpdateRes,
};
use nacho_host_local::{boot_full_kernel, build_router};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

async fn call_json<T: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    body: &Value,
) -> Result<T, Box<dyn Error>> {
    let payload = if body.is_null() {
        Payload::empty()
    } else {
        Payload::json(body)?
    };
    let out = kernel.call_service(service, method, payload).await?;
    Ok(out.parse_json()?)
}

fn find_markdown_content(node: &UiNode, target_id: &str) -> Option<String> {
    match node {
        UiNode::Markdown { id, content, .. } if id == target_id => Some(content.clone()),
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => children
            .iter()
            .rev()
            .find_map(|child| find_markdown_content(child, target_id)),
        UiNode::SplitPane { first, second, .. } => find_markdown_content(second, target_id)
            .or_else(|| find_markdown_content(first, target_id)),
        _ => None,
    }
}

struct CountingSlotPlugin {
    renders: Arc<AtomicUsize>,
}

impl PluginInstance for CountingSlotPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.counting-status-slot".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.test.counting_slot".to_owned()],
            requires: vec!["service.ui.shell".to_owned()],
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.test.counting_slot")?;
            let req = Payload::json(&json!({
                "id": "test.counting.bar",
                "plugin_id": "test.counting-status-slot",
                "service": "service.test.counting_slot",
                "slot": "status_bar",
                "priority": 10,
                "scoped_invalidation": true
            }))?;
            let _ = ctx
                .call_service("service.ui.shell", "register_slot_provider", req)
                .await?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if method != "render_ui" {
                return Payload::json(&Value::Null);
            }
            let count = self.renders.fetch_add(1, Ordering::SeqCst) + 1;
            let surface = UiSurface {
                id: "test.counting.bar".to_owned(),
                plugin_id: "test.counting-status-slot".to_owned(),
                service: "service.test.counting_slot".to_owned(),
                priority: 10,
                root: UiNode::Text {
                    value: format!("bar-render-{count}"),
                    tone: UiTone::Muted,
                    bold: false,
                },
            };
            Payload::json(&surface)
        })
    }
}

async fn seed_running_session(kernel: &Kernel, session_id: &str) -> Result<(), Box<dyn Error>> {
    let created = CreateSessionReq {
        id: session_id.to_owned(),
        title: "Streaming Thread".to_owned(),
    };
    let _ = kernel
        .call_service(services::SESSION, "create_session", Payload::json(&created)?)
        .await?;
    let user_msg = AppendEventReq {
        session_id: session_id.to_owned(),
        kind: "user_message".to_owned(),
        payload: json!({ "content": "Write a poem" }),
    };
    let _ = kernel
        .call_service(services::SESSION, "append_event", Payload::json(&user_msg)?)
        .await?;
    let select_req = UiActionReq {
        surface_id: "e2e".to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        service: "service.ui.shell".to_owned(),
        action_id: "select_session".to_owned(),
        payload: json!({ "session_id": session_id }),
    };
    let _ = kernel
        .call_service(services::UI, "dispatch_action", Payload::json(&select_req)?)
        .await?;
    let close_drawer_req = UiActionReq {
        surface_id: "e2e".to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        service: "service.ui.shell".to_owned(),
        action_id: "close_drawer".to_owned(),
        payload: Value::Null,
    };
    let _ = kernel
        .call_service(
            services::UI,
            "dispatch_action",
            Payload::json(&close_drawer_req)?,
        )
        .await?;
    let running_kv = KvPutReq {
        namespace: "loop_status".to_owned(),
        key: session_id.to_owned(),
        value: json!({ "running": true }),
    };
    let _ = kernel
        .call_service(services::STORAGE, "kv_put", Payload::json(&running_kv)?)
        .await?;
    let _ = kernel
        .emit(topics::UI_UPDATED, Payload::json(&json!({ "kind": "state" }))?)
        .await?;
    Ok(())
}

async fn emit_stream_tick(
    kernel: &Kernel,
    session_id: &str,
    delta: &str,
    full_text: &str,
) -> Result<(), Box<dyn Error>> {
    let _ = kernel
        .emit(
            topics::AGENT_DELTA,
            Payload::json(&json!({
                "session_id": session_id,
                "delta": delta,
                "text": full_text
            }))?,
        )
        .await?;
    let _ = kernel
        .emit(
            topics::UI_UPDATED,
            Payload::json(&json!({ "kind": "stream", "session_id": session_id }))?,
        )
        .await?;
    Ok(())
}

async fn fetch_update(kernel: &Kernel, since: u64) -> Result<UiUpdateRes, Box<dyn Error>> {
    kernel.drain_events().await;
    call_json(
        kernel,
        services::UI,
        "get_update",
        &serde_json::to_value(UiUpdateReq {
            since_version: Some(since),
            include_surfaces: Some(false),
        })?,
    )
    .await
}

async fn assert_http_coalesced_patch(
    kernel: &Kernel,
    rpc: Arc<rpc_acp::RpcAcpPlugin>,
    base_version: u64,
    expected_delta: &str,
) -> Result<u64, Box<dyn Error>> {
    kernel.drain_events().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = build_router(kernel.clone(), rpc);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let resp = reqwest::get(format!("http://{addr}/ui/update?since={base_version}")).await?;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.bytes().await?;
    let patch_res: UiUpdateRes = serde_json::from_slice(&body)?;
    server.abort();
    match patch_res {
        UiUpdateRes::Patch { patch } => {
            assert_eq!(patch.base_version, base_version);
            assert_eq!(
                patch.ops,
                vec![UiPatchOp::SetMarkdownContent {
                    id: "assistant-live-stream".to_owned(),
                    content: expected_delta.to_owned(),
                    append: true,
                }]
            );
            Ok(patch.version)
        }
        other => Err(format!("expected coalesced patch, got {other:?}").into()),
    }
}

async fn fetch_snapshot(kernel: &Kernel) -> Result<UiSnapshot, Box<dyn Error>> {
    kernel.drain_events().await;
    call_json(
        kernel,
        services::UI,
        "get_snapshot",
        &json!({ "include_surfaces": false }),
    )
    .await
}

async fn assert_scoped_slot_rerender(
    kernel: &Kernel,
    since: u64,
    slot_renders: &AtomicUsize,
) -> Result<(), Box<dyn Error>> {
    let scoped = UiSlotUpdatedEvent {
        plugin_id: Some("test.counting-status-slot".to_owned()),
        surface_id: None,
        slot_id: Some("status_bar".to_owned()),
        session_id: None,
        kind: Some("manual".to_owned()),
    };
    let _ = kernel
        .emit(topics::UI_SLOT_UPDATED, Payload::json(&scoped)?)
        .await?;
    assert!(matches!(
        fetch_update(kernel, since).await?,
        UiUpdateRes::Snapshot { .. }
    ));
    assert_eq!(slot_renders.load(Ordering::SeqCst), 2);
    Ok(())
}

async fn cancel_background_timers(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for owner in ["nacho.app-updater", "nacho.acp-remote", "nacho.github"] {
        let _: Value = call_json(
            kernel,
            services::TIMER,
            "cancel_owner",
            &serde_json::to_value(CancelOwnerTimersReq {
                owner_plugin_id: owner.to_owned(),
            })?,
        )
        .await?;
    }
    kernel.drain_events().await;
    Ok(())
}

#[tokio::test]
async fn streaming_deltas_serve_incremental_patches_without_rerendering_unchanged_slots()
-> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    cancel_background_timers(&kernel).await?;
    let slot_renders = Arc::new(AtomicUsize::new(0));
    kernel
        .register_plugin(
            Arc::new(CountingSlotPlugin {
                renders: Arc::clone(&slot_renders),
            }),
            Payload::empty(),
        )
        .await?;
    seed_running_session(&kernel, "stream-s1").await?;

    let initial = fetch_snapshot(&kernel).await?;
    assert!(initial.version > 0);
    assert_eq!(slot_renders.load(Ordering::SeqCst), 1);

    emit_stream_tick(&kernel, "stream-s1", "Roses", "Roses").await?;
    let UiUpdateRes::Snapshot { snapshot: first } = fetch_update(&kernel, initial.version).await?
    else {
        return Err("expected snapshot on first delta".into());
    };
    assert_eq!(
        find_markdown_content(first.root.as_ref().ok_or("missing root")?, "assistant-live-stream")
            .as_deref(),
        Some("Roses")
    );
    assert_eq!(slot_renders.load(Ordering::SeqCst), 1);

    for (chunk, full) in [
        (" are", "Roses are"),
        (" red,", "Roses are red,"),
        (" violets", "Roses are red, violets"),
    ] {
        emit_stream_tick(&kernel, "stream-s1", chunk, full).await?;
    }

    let v_after =
        assert_http_coalesced_patch(&kernel, rpc, first.version, " are red, violets").await?;
    assert_eq!(slot_renders.load(Ordering::SeqCst), 1);
    assert_eq!(
        fetch_update(&kernel, v_after).await?,
        UiUpdateRes::Unchanged { version: v_after }
    );

    let full_snap = fetch_snapshot(&kernel).await?;
    let root = full_snap.root.as_ref().ok_or("missing root")?;
    assert_eq!(
        find_markdown_content(root, "assistant-live-stream").as_deref(),
        Some("Roses are red, violets")
    );
    assert_eq!(slot_renders.load(Ordering::SeqCst), 1);
    assert_scoped_slot_rerender(&kernel, v_after, &slot_renders).await
}
