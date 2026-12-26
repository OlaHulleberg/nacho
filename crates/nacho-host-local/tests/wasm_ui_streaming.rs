pub mod common;

#[path = "common/boot.rs"]
mod boot;

use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::routing::{get, post};
use axum::{Json, Router};
use nacho_contracts::protocol::RpcNotification;
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_contracts::{services, topics};
use boot::boot_full_kernel;
use nacho_host_local::dispatch_ui_action;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio::time::timeout;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const SID: &str = "streaming";
const PROMPT: &str = "Describe a sunset";

async fn call(kernel: &Kernel, service: &str, method: &str, input: Value) -> Result<Value> {
    let out = kernel
        .call_service(service, method, Payload::json(&input)?)
        .await?;
    Ok(out.parse_json()?)
}

type FollowUp = (Value, tokio::sync::oneshot::Sender<()>);

async fn serve() -> Result<(String, mpsc::Sender<Value>, mpsc::Receiver<FollowUp>)> {
    let (submit, pending) = mpsc::channel::<FollowUp>(1);
    let apply = move |Json(request): Json<Value>| async move {
        let (ack, wait) = tokio::sync::oneshot::channel();
        let _ = submit.send((request, ack)).await;
        let _ = wait.await;
        Json(json!({"session_id":SID,"items":[],"paused":false}))
    };
    let (tx, rx) = mpsc::channel::<Value>(1);
    let rx = Arc::new(Mutex::new(Some(rx)));
    let stream = move || async move {
        let Some(receiver) = rx.lock().await.take() else {
            return Body::from("data: {\"type\":\"error\",\"message\":\"turn rejected\"}\n\n");
        };
        Body::from_stream(futures_util::stream::unfold(
            receiver,
            |mut receiver| async move {
                let frame = receiver.recv().await?;
                Some((Ok::<_, Infallible>(format!("data: {frame}\n\n")), receiver))
            },
        ))
    };
    let app = Router::new()
        .route("/sessions/streaming/turn/stream", post(stream))
        .route(
            "/sessions/streaming/service/service.loop/followups_apply",
            post(apply),
        )
        .route(
            "/sessions/streaming/events",
            get(async || Json(json!({"events":[]}))),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok((url, tx, pending))
}

async fn remount_thread_runtime(kernel: &Kernel) -> Result<()> {
    let owner = call(
        kernel,
        services::RUNTIMES,
        "get_thread_runtime",
        json!({"session_id":SID}),
    )
    .await?;
    let list = call(kernel, services::RUNTIMES, "list", Value::Null).await?;
    let plugin_id = list["runtimes"]
        .as_array()
        .and_then(|targets| targets.iter().find(|target| target["id"] == owner["runtime_id"]))
        .and_then(|target| target["plugin_id"].as_str())
        .ok_or("missing test runtime")?;
    kernel.disable(plugin_id).await?;
    kernel.enable(plugin_id).await?;
    Ok(())
}

async fn configure(kernel: &Kernel, url: &str) -> Result<()> {
    call(
        kernel,
        services::SESSION,
        "create_session",
        json!({"id":SID,"title":"Test"}),
    )
    .await?;
    for (namespace, key, value) in [
        (
            "ui_state",
            "studio",
            json!({"selected_session_id":SID,"drawer":"closed"}),
        ),
        (
            "runtime_cf",
            "config",
            json!({
                "account":"test","worker_url":url,"worker_api":6,
                "device_id":"dev_test","api_token":"ndev_test"
            }),
        ),
    ] {
        call(
            kernel,
            services::STORAGE,
            "kv_put",
            json!({ "namespace":namespace,"key":key,"value":value }),
        )
        .await?;
    }
    call(
        kernel,
        services::RUNTIMES,
        "set_thread_runtime",
        json!({"session_id":SID,"runtime_id":"cloudflare"}),
    )
    .await?;
    remount_thread_runtime(kernel).await?;
    call(
        kernel,
        services::PROJECTS,
        "bind_session",
        json!({"session_id":SID,"project_id":""}),
    )
    .await?;
    let saved = call(
        kernel,
        services::PROVIDERS,
        "save_provider",
        json!({
            "provider_id":"anthropic","model":"claude-sonnet-4-5","api_key":"test-placeholder"
        }),
    )
    .await?;
    assert_eq!(saved["ready"], true);
    Ok(())
}

async fn read(kernel: &Kernel, namespace: &str) -> Result<Value> {
    Ok(call(
        kernel,
        services::STORAGE,
        "kv_get",
        json!({"namespace":namespace,"key":SID}),
    )
    .await?["value"]
        .take())
}

async fn update(kernel: &Kernel, version: &mut u64) -> Result<String> {
    kernel.drain_events().await;
    let req = json!({"since_version":*version,"include_surfaces":false});
    let mut res = call(kernel, services::UI, "get_update", req).await?;
    if res["kind"] == "patch" {
        assert_eq!(res["patch"]["base_version"], *version);
        res = call(
            kernel,
            services::UI,
            "get_update",
            json!({"include_surfaces":false}),
        )
        .await?;
    }
    let snapshot = &res["snapshot"];
    let next = snapshot["version"]
        .as_u64()
        .ok_or_else(|| format!("expected snapshot, got {res}"))?;
    assert!(next > *version);
    *version = next;
    Ok(snapshot["root"].to_string())
}

async fn notification(
    rx: &mut broadcast::Receiver<RpcNotification>,
    topic: &str,
    kind: &str,
) -> Result<()> {
    loop {
        let params = timeout(Duration::from_secs(5), rx.recv()).await??.params;
        if params["topic"] == topic && (kind.is_empty() || params["data"]["kind"] == kind) {
            return Ok(());
        }
    }
}

async fn send(
    kernel: Kernel,
    text: &str,
) -> std::result::Result<UiActionRes, nacho_kernel::KernelError> {
    let request = UiActionReq {
        surface_id: "nacho.ui.conversation.center-stage".into(),
        plugin_id: "nacho.ui.conversation".into(),
        service: "service.ui.conversation".into(),
        action_id: "send_prompt".into(),
        payload: json!({"text":text}),
    };
    dispatch_ui_action(&kernel, &request).await?.parse_json()
}

fn event(seq: u64, kind: &str, content: &str) -> Value {
    json!({"type":"event","event":{"session_id":SID,"seq":seq,"kind":kind,"payload":{"content":content}}})
}

async fn exercise(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    tx: mpsc::Sender<Value>,
    followups: mpsc::Receiver<FollowUp>,
) -> Result<()> {
    let mut version = 0;
    let initial = update(kernel, &mut version).await?;
    assert!(initial.contains("conv-send"));
    assert!(initial.contains("\"submit_preview\"") && initial.contains("\"layout_transition\""));
    let start = Instant::now();
    let turn = tokio::spawn(send(kernel.clone(), PROMPT));
    verify_pending(kernel, rx, &mut version, start).await?;
    verify_fast_pin(kernel, &turn).await?;
    verify_user(kernel, rx, &tx, &mut version).await?;
    assert!(!turn.is_finished());
    verify_stream(kernel, rx, &tx, &mut version, followups).await?;
    assert!(!turn.is_finished());
    tx.send(event(4, "assistant_message", "gold sky")).await?;
    tx.send(
        json!({"type":"done","turn":{"session_id":SID,"turn_id":1,"step":1,
        "phase":{"phase":"completed","answer":"gold sky"},"steps_executed":1}}),
    )
    .await?;
    drop(tx);
    assert!(timeout(Duration::from_secs(5), turn).await???.ok);
    verify_finish(kernel, &mut version).await
}

async fn verify_steer(
    kernel: &Kernel,
    version: &mut u64,
    mut followups: mpsc::Receiver<FollowUp>,
) -> Result<()> {
    let steer = tokio::spawn(send(kernel.clone(), "change direction"));
    let (request, ack) = followups.recv().await.ok_or("missing follow-up")?;
    assert_eq!(request["op"]["mode"], "steer");
    let pending = update(kernel, version).await?;
    assert!(pending.contains("Steering…") && pending.contains("change direction"));
    assert!(pending.contains("assistant-live-stream"));
    ack.send(()).map_err(|_| "follow-up disconnected")?;
    assert!(steer.await??.ok);
    let consumed = update(kernel, version).await?;
    assert!(!consumed.contains("change direction"));
    Ok(())
}

async fn verify_fast_pin<T>(kernel: &Kernel, turn: &tokio::task::JoinHandle<T>) -> Result<()> {
    assert!(!turn.is_finished());
    let request = UiActionReq {
        surface_id: "pin-row".into(),
        plugin_id: "nacho.ui.conversation".into(),
        service: "service.ui.conversation".into(),
        action_id: "toggle_pin_model".into(),
        payload: json!({"provider_id":"test", "model":"choice"}),
    };
    let start = Instant::now();
    let pins = async {
        tokio::try_join!(
            dispatch_ui_action(kernel, &request),
            dispatch_ui_action(kernel, &request),
        )
    };
    let (first, second) = timeout(Duration::from_millis(150), pins).await??;
    let elapsed = start.elapsed();
    eprintln!("Two pin toggles while sending took {elapsed:?}");
    assert!(elapsed < Duration::from_millis(150));
    let first: UiActionRes = first.parse_json()?;
    let second: UiActionRes = second.parse_json()?;
    assert!(first.ok && second.ok);
    assert_ne!(first.data["pinned"], second.data["pinned"]);
    assert!(!turn.is_finished());
    Ok(())
}

async fn verify_pending(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    version: &mut u64,
    start: Instant,
) -> Result<()> {
    notification(rx, topics::UI_UPDATED, "state").await?;
    let notified = start.elapsed();
    let draft = update(kernel, version).await?;
    let rendered = start.elapsed();
    eprintln!("Pending user notification in {notified:?}, snapshot in {rendered:?}");
    assert_eq!(draft.matches("\"id\":\"user-pending\"").count(), 1);
    assert_eq!(draft.matches("\"id\":\"composer-preview-text\"").count(), 1);
    assert!(draft.contains("\"key\":\"user-turn-pending\""));
    assert!(draft.contains(PROMPT) && draft.contains("Working…"));
    assert!(draft.contains("conversation-activity"));
    assert_eq!(read(kernel, "loop_pending_user").await?["prompt"], PROMPT);
    let transcript = call(
        kernel,
        services::SESSION,
        "get_events",
        json!({"session_id":SID}),
    )
    .await?;
    assert_eq!(transcript["events"], json!([]));
    Ok(())
}

async fn verify_user(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    tx: &mpsc::Sender<Value>,
    version: &mut u64,
) -> Result<()> {
    tx.send(event(1, "user_message", PROMPT)).await?;
    notification(rx, topics::UI_UPDATED, "stream_event").await?;
    let recorded = update(kernel, version).await?;
    assert!(recorded.contains("\"key\":\"user-turn-1\""));
    assert_eq!(recorded.matches("\"id\":\"user-").count(), 1);
    assert!(recorded.contains("\"id\":\"user-1\"") && recorded.contains(PROMPT));
    assert!(read(kernel, "loop_pending_user").await?.is_null());
    Ok(())
}

async fn verify_thinking(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    tx: &mpsc::Sender<Value>,
    version: &mut u64,
) -> Result<()> {
    for (detail, label) in [
        ("Thinking...", "Thinking..."),
        ("Thinking: Choosing colors", "Choosing colors"),
    ] {
        tx.send(json!({
            "type":"status",
            "status":{"session_id":SID,"running":true,"step":1,"detail":detail}
        }))
        .await?;
        notification(rx, topics::UI_UPDATED, "status").await?;
        let live = update(kernel, version).await?;
        assert!(live.contains("conversation-activity"));
        let expected = format!("\"label\":\"{label}\"");
        assert_eq!(live.matches(&expected).count(), 1);
    }
    Ok(())
}

async fn verify_stream(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    tx: &mpsc::Sender<Value>,
    version: &mut u64,
    followups: mpsc::Receiver<FollowUp>,
) -> Result<()> {
    verify_thinking(kernel, rx, tx, version).await?;
    for (delta, text) in [("gold", "gold"), (" sky", "gold sky")] {
        tx.send(json!({"type":"delta","delta":delta})).await?;
        notification(rx, topics::AGENT_DELTA, "").await?;
        notification(rx, topics::UI_UPDATED, "stream").await?;
        let live = update(kernel, version).await?;
        assert!(live.contains("assistant-live-stream"));
        assert!(live.contains("conversation-activity"));
        assert!(!live.contains("\"label\":\"Choosing colors\""));
        assert!(live.contains("\"key\":\"reply-live\""));
        assert!(live.contains(&format!("\"content\":\"{text}\"")));
    }
    verify_steer(kernel, version, followups).await?;
    verify_stream_title(kernel, rx, version).await?;
    verify_command(kernel, rx, tx, version).await
}

async fn verify_command(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    tx: &mpsc::Sender<Value>,
    version: &mut u64,
) -> Result<()> {
    let mut call = event(2, "tool_call", "");
    call["event"]["payload"] = json!({
        "name":"run_command","call_id":"cmd","arguments":{"command":"echo hello"}
    });
    tx.send(call).await?;
    notification(rx, topics::UI_UPDATED, "stream_event").await?;
    let running = update(kernel, version).await?;
    assert!(running.contains("$ echo hello"));
    assert!(running.contains("conversation-activity"));
    verify_command_chunks(kernel, rx, tx, version).await?;
    verify_command_result(kernel, rx, tx, version).await
}

async fn verify_command_chunks(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    tx: &mpsc::Sender<Value>,
    version: &mut u64,
) -> Result<()> {
    for (chunk, text) in [("line", "line"), (" one", "line one")] {
        tx.send(json!({"type":"exec_output","call_id":"cmd","chunk":chunk}))
            .await?;
        notification(rx, topics::EXEC_OUTPUT, "").await?;
        notification(rx, topics::UI_UPDATED, "exec_stream").await?;
        let live = update(kernel, version).await?;
        assert!(!live.contains("exec-live-stream"));
        let root = serde_json::from_str(&live)?;
        let card = command_card(&root).ok_or("missing running command")?;
        assert_eq!(card["default_open"], false);
        assert_eq!(card["children"][1]["value"], text);
    }
    Ok(())
}

async fn verify_command_result(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    tx: &mpsc::Sender<Value>,
    version: &mut u64,
) -> Result<()> {
    let mut result = event(3, "tool_result", "");
    result["event"]["payload"] =
        json!({"call_id":"cmd","result":{"ok":true,"output":"final output"}});
    tx.send(result).await?;
    notification(rx, topics::UI_UPDATED, "stream_event").await?;
    let finished = update(kernel, version).await?;
    let root = serde_json::from_str(&finished)?;
    let card = command_card(&root).ok_or("missing completed command")?;
    assert_eq!(card["children"][1]["value"], "final output");
    assert_eq!(card["trailing"], "ok");
    assert!(!finished.contains("line one"));
    assert!(read(kernel, "exec_stream").await?.is_null());
    Ok(())
}

fn command_card(node: &Value) -> Option<&Value> {
    if node["id"] == "tool-streaming-2-cmd" {
        return Some(node);
    }
    match node {
        Value::Object(map) => map.values().find_map(command_card),
        Value::Array(list) => list.iter().find_map(command_card),
        _ => None,
    }
}

fn contains_renamed_header(node: &Value) -> bool {
    if node["style"]["key"] == format!("header-title-{SID}") {
        return node["children"][0]["value"] == "Renamed during streaming";
    }
    match node {
        Value::Object(map) => map.values().any(contains_renamed_header),
        Value::Array(list) => list.iter().any(contains_renamed_header),
        _ => false,
    }
}

async fn verify_stream_title(
    kernel: &Kernel,
    rx: &mut broadcast::Receiver<RpcNotification>,
    version: &mut u64,
) -> Result<()> {
    call(
        kernel,
        services::SESSION,
        "set_title",
        json!({"id":SID,"title":"Renamed during streaming","source":"manual"}),
    )
    .await?;
    notification(rx, topics::UI_UPDATED, "session_title").await?;
    let renamed = update(kernel, version).await?;
    assert!(renamed.contains("gold sky"));
    let root: Value = serde_json::from_str(&renamed)?;
    assert!(contains_renamed_header(&root));
    Ok(())
}

fn assert_finished_view(final_view: &str) {
    assert!(!final_view.contains("conversation-activity"));
    assert!(final_view.contains("\"key\":\"reply-4\""));
    assert_eq!(final_view.matches("\"id\":\"user-").count(), 1);
    assert!(final_view.contains("\"id\":\"assistant-4\"") && final_view.contains("gold sky"));
    assert!(
        !final_view.contains("assistant-live-stream") && !final_view.contains("exec-live-stream")
    );
}

async fn verify_finish(kernel: &Kernel, version: &mut u64) -> Result<()> {
    assert_finished_view(&update(kernel, version).await?);
    assert!(read(kernel, "loop_pending_user").await?.is_null());
    assert!(!send(kernel.clone(), "reject this turn").await?.ok);
    assert!(!update(kernel, version).await?.contains("reject this turn"));
    for ns in ["loop_pending_user", "loop_stream", "exec_stream"] {
        assert!(read(kernel, ns).await?.is_null());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compiled_conversation_streams_during_send_with_native_and_compiled_shell() -> Result<()> {
    let shell = common::build_wasm("plugins/ui-shell")?;
    let conversation = common::build_wasm("plugins/ui-conversation")?;
    for wasm_shell in [false, true] {
        eprintln!("Compiled conversation with WASM shell = {wasm_shell}");
        let (kernel, rpc) = boot_full_kernel(None).await?;
        let mut instances = Vec::new();
        if wasm_shell {
            instances.push(kernel.load_instance_bytes(&shell)?);
        }
        instances.push(kernel.load_instance_bytes(&conversation)?);
        kernel
            .replace_batch(instances, Arc::new(()), async { Ok(()) }, || Ok(()))
            .await?;
        let (url, tx, followups) = serve().await?;
        configure(&kernel, &url).await?;
        let mut rx = rpc.subscribe_notifications();
        let streaming = exercise(&kernel, &mut rx, tx, followups);
        timeout(Duration::from_secs(20), streaming).await??;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn compiled_registry_and_shell_refresh_on_a_client_change_at_the_same_width() -> Result<()> {
    use nacho_contracts::ui::{UiClientContext, UiFormFactor, UiInput, UiUpdateRes, UiViewport};
    use nacho_host_local::client::UiTransport;

    let (kernel, _rpc) = boot_full_kernel(None).await?;
    let mut guests = Vec::new();
    for plugin in ["plugins/ui-registry", "plugins/ui-shell"] {
        guests.push(kernel.load_instance_bytes(&common::build_wasm(plugin)?)?);
    }
    kernel
        .replace_batch(guests, Arc::new(()), async { Ok(()) }, || Ok(()))
        .await?;
    kernel.drain_events().await;
    let backend = UiTransport::InProcess { kernel };
    let desktop = UiClientContext {
        os: "linux".to_owned(),
        form_factor: UiFormFactor::Desktop,
        input: UiInput::Pointer,
        viewport: UiViewport::Compact,
    };
    let phone = UiClientContext {
        os: "android".to_owned(),
        form_factor: UiFormFactor::Mobile,
        input: UiInput::Touch,
        viewport: UiViewport::Compact,
    };
    let first = backend.get_ui_snapshot_with_context(&desktop).await?;
    assert!(first.root.is_some());
    let mut version = first.version;
    for client in [&phone, &desktop] {
        let update = backend
            .get_ui_update_with_context(Some(version), client)
            .await?;
        let UiUpdateRes::Snapshot { snapshot } = update else {
            return Err("new client needs a fresh tree".into());
        };
        assert!(snapshot.root.is_some());
        assert_ne!(snapshot.version, version);
        version = snapshot.version;
    }
    Ok(())
}
