use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use nacho_contracts::services;
use nacho_host_local::{
    boot_full_kernel, build_router, build_router_with_token, serve_stdio_lines,
};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const TIMEOUT: Duration = Duration::from_secs(20);

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
type StdioReader = Lines<BufReader<DuplexStream>>;

struct NoopPlugin;

impl PluginInstance for NoopPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.noop".to_owned(),
            version: "0.1.0".to_owned(),
            provides: Vec::new(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        _ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async { Ok(()) })
    }
}

struct UiSurfacePlugin;

impl PluginInstance for UiSurfacePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.ui".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec!["service.test.ui".to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service("service.test.ui")?;
            let surface = json!({
                "id": "test.ui.surface",
                "plugin_id": "test.ui",
                "service": "service.test.ui",
                "priority": 5,
                "root": { "type": "text", "value": "ui test" }
            });
            let theme = json!({
                "plugin_id": "test.ui",
                "priority": 5,
                "patch": { "accent": "#ff0000" }
            });
            ctx.call_service(services::UI, "register_surface", Payload::json(&surface)?)
                .await?;
            ctx.call_service(services::UI, "set_theme_patch", Payload::json(&theme)?)
                .await?;
            Ok(())
        })
    }
}

fn collect_topic(message: &Value, topics: &mut Vec<String>) {
    if message.get("method").and_then(Value::as_str) == Some("session/update")
        && let Some(topic) = message.pointer("/params/topic").and_then(Value::as_str)
    {
        topics.push(topic.to_owned());
    }
}

async fn next_message(ws: &mut Ws) -> Result<Value, Box<dyn Error>> {
    loop {
        let frame = tokio::time::timeout(TIMEOUT, ws.next())
            .await?
            .ok_or("websocket closed")??;
        match frame {
            Message::Text(text) => return Ok(serde_json::from_str(text.as_str())?),
            Message::Close(_) => return Err("websocket closed".into()),
            _ => continue,
        }
    }
}

async fn read_response(ws: &mut Ws, id: i64) -> Result<(Value, Vec<String>), Box<dyn Error>> {
    let mut topics = Vec::new();
    loop {
        let message = next_message(ws).await?;
        collect_topic(&message, &mut topics);
        if message.get("id").and_then(Value::as_i64) == Some(id) {
            return Ok((message, topics));
        }
    }
}

async fn call(
    ws: &mut Ws,
    id: i64,
    method: &str,
    params: Value,
) -> Result<(Value, Vec<String>), Box<dyn Error>> {
    let request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    ws.send(Message::Text(serde_json::to_string(&request)?.into()))
        .await?;
    read_response(ws, id).await
}

async fn drain_until_done(ws: &mut Ws, topics: &mut Vec<String>) -> Result<(), Box<dyn Error>> {
    while !topics.iter().any(|topic| topic == "agent.done") {
        let message = next_message(ws).await?;
        collect_topic(&message, topics);
    }
    Ok(())
}

async fn check_plugin_status(ws: &mut Ws) -> Result<(), Box<dyn Error>> {
    let (status, _) = call(ws, 5, "nacho/status", json!({})).await?;
    let plugins = status["result"]["plugins"]
        .as_array()
        .ok_or("missing plugins")?;
    for expected in [
        "nacho.rpc-acp",
        "nacho.host.kernel-control",
        "nacho.session-log",
        "nacho.llm",
        "nacho.codemode",
        "nacho.durable-loop",
        "nacho.ui-registry",
    ] {
        assert!(
            plugins.iter().any(|plugin| plugin["id"] == expected),
            "missing plugin {expected}"
        );
    }
    Ok(())
}

async fn check_http(addr: SocketAddr) -> Result<(), Box<dyn Error>> {
    let client = reqwest::Client::new();
    let request = json!({"jsonrpc": "2.0", "id": 99, "method": "initialize", "params": {}});
    let text = client
        .post(format!("http://{addr}/rpc"))
        .header("content-type", "application/json")
        .body(serde_json::to_string(&request)?)
        .send()
        .await?
        .text()
        .await?;
    let response: Value = serde_json::from_str(&text)?;
    assert_eq!(response["result"]["agent_name"], "nacho");

    let status_text = client
        .get(format!("http://{addr}/status"))
        .send()
        .await?
        .text()
        .await?;
    let status: Value = serde_json::from_str(&status_text)?;
    let services = status["active_services"]
        .as_array()
        .ok_or("missing services")?;
    assert!(services.iter().any(|service| service == "service.rpc"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn websocket_rpc_streams_and_controls_plugins() -> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    kernel
        .register_plugin(Arc::new(NoopPlugin), Payload::empty())
        .await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(kernel, rpc)).await;
    });
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await?;

    let (init, _) = call(&mut ws, 1, "initialize", json!({})).await?;
    assert_eq!(init["result"]["agent_name"], "nacho");
    let (created, _) = call(
        &mut ws,
        2,
        "session/new",
        json!({"id": "s1", "title": "RPC"}),
    )
    .await?;
    assert_eq!(created["result"]["id"], "s1");

    let prompt = json!({"session_id": "s1", "prompt": "Create hello.txt"});
    let (turn, mut topics) = call(&mut ws, 3, "session/prompt", prompt).await?;
    assert_eq!(turn["result"]["phase"]["phase"], "completed");
    drain_until_done(&mut ws, &mut topics).await?;
    assert!(topics.iter().any(|topic| topic == "agent.tool_call"));
    assert!(topics.iter().any(|topic| topic == "agent.done"));

    let (workspace, _) = call(&mut ws, 4, "nacho/workspace", json!({"session_id": "s1"})).await?;
    assert_eq!(
        workspace["result"]["files"]["hello.txt"],
        "Hello from Nacho!"
    );
    check_plugin_status(&mut ws).await?;

    let unload = json!({"plugin_id": "test.noop"});
    let (unloaded, _) = call(&mut ws, 6, "nacho/plugin/unload", unload).await?;
    assert_eq!(unloaded["result"]["unloaded"], "test.noop");
    let (after, _) = call(&mut ws, 7, "nacho/status", json!({})).await?;
    let plugins = after["result"]["plugins"]
        .as_array()
        .ok_or("missing plugins")?;
    assert!(!plugins.iter().any(|plugin| plugin["id"] == "test.noop"));

    check_http(addr).await?;
    server.abort();
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn ui_snapshot_tracks_surfaces_and_theme_lifecycle() -> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    kernel
        .register_plugin(Arc::new(UiSurfacePlugin), Payload::empty())
        .await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(kernel, rpc)).await;
    });
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await?;

    let (snapshot, _) = call(&mut ws, 1, "nacho/ui/snapshot", json!({})).await?;
    assert!(snapshot["result"]["root"].is_object());
    let surfaces = snapshot["result"]["surfaces"]
        .as_array()
        .ok_or("missing surfaces")?;
    assert!(surfaces.iter().any(|s| s["id"] == "nacho.ui.shell.window-root"));
    assert!(surfaces.iter().any(|s| s["id"] == "test.ui.surface"));
    assert_eq!(snapshot["result"]["theme"]["accent"], "#ff0000");

    let unload = json!({"plugin_id": "test.ui"});
    call(&mut ws, 2, "nacho/plugin/unload", unload).await?;

    let (after, _) = call(&mut ws, 3, "nacho/ui/snapshot", json!({})).await?;
    assert!(after["result"]["root"].is_object());
    let surfaces = after["result"]["surfaces"]
        .as_array()
        .ok_or("missing surfaces")?;
    assert!(surfaces.iter().any(|s| s["id"] == "nacho.ui.shell.window-root"));
    assert!(!surfaces.iter().any(|s| s["id"] == "test.ui.surface"));
    assert_eq!(after["result"]["theme"]["accent"], "#EF9869");

    server.abort();
    Ok(())
}

async fn next_stdio_line(reader: &mut StdioReader) -> Result<Value, Box<dyn Error>> {
    let line = tokio::time::timeout(TIMEOUT, reader.next_line())
        .await??
        .ok_or("stdio closed")?;
    Ok(serde_json::from_str(&line)?)
}

async fn stdio_call(
    writer: &mut DuplexStream,
    reader: &mut StdioReader,
    request: Value,
) -> Result<(Value, Vec<String>), Box<dyn Error>> {
    let id = request["id"].as_i64().ok_or("missing request id")?;
    let mut line = serde_json::to_string(&request)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    let mut topics = Vec::new();
    loop {
        let message = next_stdio_line(reader).await?;
        collect_topic(&message, &mut topics);
        if message.get("id").and_then(Value::as_i64) == Some(id) {
            return Ok((message, topics));
        }
    }
}

async fn drain_stdio_until_done(
    reader: &mut StdioReader,
    topics: &mut Vec<String>,
) -> Result<(), Box<dyn Error>> {
    while !topics.iter().any(|topic| topic == "agent.done") {
        let message = next_stdio_line(reader).await?;
        collect_topic(&message, topics);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn stdio_acp_streams_responses_and_updates() -> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let (mut writer, server_reader) = tokio::io::duplex(1 << 20);
    let (server_writer, client_reader) = tokio::io::duplex(1 << 20);
    let server = tokio::spawn(serve_stdio_lines(server_reader, server_writer, kernel, rpc));
    let mut reader = BufReader::new(client_reader).lines();

    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}});
    let (init, _) = stdio_call(&mut writer, &mut reader, init).await?;
    assert_eq!(init["result"]["agent_name"], "nacho");

    let create = json!({"jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {"id": "stdio-1", "title": "Stdio"}});
    let (created, _) = stdio_call(&mut writer, &mut reader, create).await?;
    assert_eq!(created["result"]["id"], "stdio-1");

    let prompt = json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt", "params": {"session_id": "stdio-1", "prompt": "Create hello.txt"}});
    let (turn, mut topics) = stdio_call(&mut writer, &mut reader, prompt).await?;
    assert_eq!(turn["result"]["phase"]["phase"], "completed");
    drain_stdio_until_done(&mut reader, &mut topics).await?;
    assert!(topics.iter().any(|topic| topic == "agent.tool_call"));
    assert!(topics.iter().any(|topic| topic == "agent.done"));

    drop(writer);
    server.await??;
    Ok(())
}

async fn authed_get_json(
    client: &reqwest::Client,
    url: String,
    auth: &str,
) -> Result<Value, Box<dyn Error>> {
    let text = client
        .get(url)
        .header("authorization", auth)
        .send()
        .await?
        .text()
        .await?;
    Ok(serde_json::from_str(&text)?)
}

async fn authed_post_text(
    client: &reqwest::Client,
    url: String,
    auth: &str,
    body: &Value,
) -> Result<String, Box<dyn Error>> {
    Ok(client
        .post(url)
        .header("authorization", auth)
        .header("content-type", "application/json")
        .body(serde_json::to_string(body)?)
        .send()
        .await?
        .text()
        .await?)
}

#[tokio::test(flavor = "multi_thread")]
async fn remote_http_sse_and_bearer_auth() -> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let router = build_router_with_token(kernel, rpc, Some("secret-token".to_owned()));
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let client = reqwest::Client::new();
    let unauth = client
        .get(format!("http://{addr}/sessions/r1/status"))
        .send()
        .await?;
    assert_eq!(unauth.status().as_u16(), 401);

    let auth = "Bearer secret-token";
    let status = client
        .get(format!("http://{addr}/sessions/r1/status"))
        .header("authorization", auth)
        .send()
        .await?;
    assert_eq!(status.status().as_u16(), 200);

    let synced_text = authed_post_text(
        &client,
        format!("http://{addr}/sessions/r1/workspace"),
        auth,
        &json!({ "files": { "seed.txt": "seeded" } }),
    )
    .await?;
    let synced: Value = serde_json::from_str(&synced_text)?;
    assert_eq!(synced["synced"], 1);

    let turn_req = json!({
        "session_id": "r1",
        "prompt": "Create hello.txt",
        "model_config": { "provider": "mock", "model": "mock-v1" },
        "max_steps": 8
    });
    let stream_text = authed_post_text(
        &client,
        format!("http://{addr}/sessions/r1/turn/stream"),
        auth,
        &turn_req,
    )
    .await?;
    assert!(stream_text.contains("\"type\":\"event\""));
    assert!(stream_text.contains("\"type\":\"done\""));
    assert!(stream_text.contains("\"completed\""));

    let workspace = authed_get_json(&client, format!("http://{addr}/sessions/r1/workspace"), auth).await?;
    assert_eq!(workspace["files"]["seed.txt"], "seeded");
    assert_eq!(workspace["files"]["hello.txt"], "Hello from Nacho!");

    let events = authed_get_json(
        &client,
        format!("http://{addr}/sessions/r1/events?after_seq=0"),
        auth,
    )
    .await?;
    assert!(!events["events"].as_array().ok_or("events")?.is_empty());

    server.abort();
    Ok(())
}

#[derive(Default)]
struct BlockedTurn {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl PluginInstance for BlockedTurn {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.blocked".into(),
            version: "1".into(),
            provides: [
                services::SESSION,
                services::LOOP,
                services::WORKSPACE,
                services::UI,
            ]
            .map(str::to_owned)
            .into(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        _: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if method == "run_turn" {
                self.started.notify_one();
                self.release.notified().await;
            }
            Payload::json(&json!({"method":method}))
        })
    }
}

#[tokio::test]
async fn websocket_ui_update_overtakes_blocked_prompt() -> Result<(), Box<dyn Error>> {
    let kernel =
        nacho_kernel::Kernel::with_policy(nacho_host_local::default_host_dispatch_policy());
    let turn = Arc::new(BlockedTurn::default());
    let rpc = Arc::new(rpc_acp::RpcAcpPlugin::new());
    kernel
        .register_plugin(turn.clone(), Payload::empty())
        .await?;
    kernel
        .register_plugin(rpc.clone(), Payload::empty())
        .await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, build_router(kernel, rpc)).await;
    });
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws")).await?;
    let prompt = json!({"jsonrpc":"2.0","id":1,"method":"session/prompt",
        "params":{"session_id":"test","prompt":"hold"}});
    ws.send(Message::Text(prompt.to_string().into())).await?;
    let short = Duration::from_secs(2);
    tokio::time::timeout(short, turn.started.notified()).await?;
    let (fast, _) =
        tokio::time::timeout(short, call(&mut ws, 2, "nacho/ui/update", json!({}))).await??;
    assert_eq!(fast["result"]["method"], "get_update");
    turn.release.notify_one();
    let (slow, _) = read_response(&mut ws, 1).await?;
    assert_eq!(slow["result"]["method"], "run_turn");
    ws.close(None).await?;
    server.abort();
    Ok(())
}
