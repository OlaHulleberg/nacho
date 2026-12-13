use std::collections::BTreeMap;
use std::error::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use nacho_contracts::acp_remote::{
    AcpHarnessAuthReq, AcpHarnessLaunchSpec, AcpHarnessProfile, AcpHarnessUpdateSpec,
    AcpHarnessVersionStatus, AcpHostDescriptor, AcpHostEndpoint, AcpHostKind, AcpHostReadiness,
    AcpLatestVersionSource, AcpProtocol, AcpProxyInstalledVersion, AcpProxyUpdateRes,
    AcpProxyVersionsCheckRes, AcpRemoteConfig, AcpStaticEndpointConfig, AcpUpdatePhase,
    EnsureAcpEndpointReq, ListAcpRemoteRes, RegisterAcpHostReq,
};
use nacho_contracts::agent::{ExternalTurnReq, LoopCheckpoint, LoopPhase, RunTurnReq, TurnRes};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::protocol::PluginToggleReq;
use nacho_contracts::session::{
    CheckpointSaveReq, CreateSessionReq, GetEventsReq, GetEventsRes, SessionMeta,
};
use nacho_contracts::storage::{KvGetReq, KvGetRes, KvListReq, KvListRes, KvPutReq};
use nacho_contracts::{services, topics};
use nacho_host_local::{boot_full_kernel, build_router_with_token};
use nacho_kernel::{BoxFuture, Context, Kernel, KernelError, Manifest, Payload, PluginInstance};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn call_json<Req: Serialize, Res: DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    req: &Req,
) -> Result<Res, Box<dyn Error>> {
    let payload = Payload::json(req)?;
    let out = kernel.call_service(service, method, payload).await?;
    Ok(out.parse_json()?)
}

async fn spawn_router(router: axum::Router) -> Result<SocketAddr, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    Ok(addr)
}

async fn post_mcp(
    client: &reqwest::Client,
    addr: SocketAddr,
    session_id: &str,
    token: Option<&str>,
    body: &Value,
) -> Result<reqwest::Response, Box<dyn Error>> {
    let mut req = client
        .post(format!("http://{addr}/sessions/{session_id}/mcp"))
        .header("content-type", "application/json")
        .body(serde_json::to_string(body)?);
    if let Some(tok) = token {
        req = req.header("authorization", format!("Bearer {tok}"));
    }
    Ok(req.send().await?)
}

async fn response_json(resp: reqwest::Response) -> Result<Value, Box<dyn Error>> {
    let bytes = resp.bytes().await?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[tokio::test]
async fn acp_remote_mounts_hosts_harnesses_and_enforces_scoped_mcp_tokens()
-> Result<(), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let state: ListAcpRemoteRes =
        call_json(&kernel, services::ACP_REMOTE, "list", &Value::Null).await?;
    assert!(state.hosts.iter().any(|h| h.id == "http"));
    assert!(state.hosts.iter().any(|h| h.id == "boat"));
    assert!(state.harnesses.iter().any(|h| h.id == "claude"));
    assert!(state.harnesses.iter().any(|h| h.id == "codex"));
    assert!(state.harnesses.iter().any(|h| h.id == "opencode"));
    assert!(state.harnesses.iter().any(|h| h.id == "vibe"));

    let _: Value = call_json(
        &kernel,
        services::KERNEL_CONTROL,
        "disable_plugin",
        &PluginToggleReq {
            plugin_id: "nacho.acp-harness-vibe".to_owned(),
        },
    )
    .await?;
    let after_disable: ListAcpRemoteRes =
        call_json(&kernel, services::ACP_REMOTE, "list", &Value::Null).await?;
    assert!(after_disable.harnesses.iter().all(|h| h.id != "vibe"));

    let _: Value = call_json(
        &kernel,
        services::STORAGE,
        "kv_put",
        &KvPutReq {
            namespace: "mcp_turn_tokens".to_owned(),
            key: "scoped-turn-tok".to_owned(),
            value: Value::String("s1".to_owned()),
        },
    )
    .await?;

    let router = build_router_with_token(kernel, rpc, Some("master-secret".to_owned()));
    let addr = spawn_router(router).await?;
    verify_mcp_auth_and_tools(addr).await
}

async fn verify_mcp_auth_and_tools(addr: SocketAddr) -> Result<(), Box<dyn Error>> {
    let client = reqwest::Client::new();
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
    let list = json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} });

    assert_eq!(
        post_mcp(&client, addr, "s1", None, &init).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        post_mcp(&client, addr, "s2", Some("scoped-turn-tok"), &init)
            .await?
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let non_mcp = client
        .post(format!("http://{addr}/auth/ws-ticket"))
        .header("authorization", "Bearer scoped-turn-tok")
        .send()
        .await?;
    assert_eq!(non_mcp.status(), StatusCode::UNAUTHORIZED);

    let ok_init = post_mcp(&client, addr, "s1", Some("scoped-turn-tok"), &init).await?;
    assert_eq!(ok_init.status(), StatusCode::OK);
    let init_json = response_json(ok_init).await?;
    assert_eq!(init_json["result"]["serverInfo"]["name"], "nacho-session-mcp");

    let ok_tools = post_mcp(&client, addr, "s1", Some("scoped-turn-tok"), &list).await?;
    assert_eq!(ok_tools.status(), StatusCode::OK);
    let tools_json = response_json(ok_tools).await?;
    assert!(tools_json["result"]["tools"].is_array());
    Ok(())
}

#[derive(Clone, Copy)]
enum SseServerMode {
    DropConnectionCloseAfterToolAndDelta,
    DropChunkedAfterToolAndDelta,
    CompleteWithDone,
}

struct MockSseProxyServer {
    addr: SocketAddr,
    post_count: Arc<AtomicUsize>,
    mode: Arc<Mutex<SseServerMode>>,
}

impl MockSseProxyServer {
    async fn start(initial_mode: SseServerMode) -> Result<Self, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let post_count = Arc::new(AtomicUsize::new(0));
        let mode = Arc::new(Mutex::new(initial_mode));
        let count_task = Arc::clone(&post_count);
        let mode_task = Arc::clone(&mode);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let count = Arc::clone(&count_task);
                let current_mode = *mode_task
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                tokio::spawn(async move {
                    let _ = handle_raw_sse_connection(stream, count, current_mode).await;
                });
            }
        });
        Ok(Self {
            addr,
            post_count,
            mode,
        })
    }

    fn set_mode(&self, next: SseServerMode) {
        *self
            .mode
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = next;
    }

    fn reset_posts(&self) {
        self.post_count.store(0, Ordering::SeqCst);
    }

    fn posts(&self) -> usize {
        self.post_count.load(Ordering::SeqCst)
    }
}

async fn read_http_request(stream: &mut TcpStream) -> Result<String, Box<dyn Error + Send + Sync>> {
    let mut buf = Vec::new();
    let mut tmp = [0_u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut tmp).await?;
        if read == 0 {
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        buf.extend_from_slice(&tmp[..read]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let content_len = parse_content_length(&head);
    while buf.len() < header_end + content_len {
        let read = stream.read(&mut tmp).await?;
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..read]);
    }
    Ok(head)
}

fn parse_content_length(headers: &str) -> usize {
    headers
        .lines()
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| val.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0)
}

fn build_sse_response_bytes(mode: SseServerMode) -> Vec<u8> {
    let partial_events = concat!(
        "data: {\"type\":\"tool_call\",\"tool\":\"run_command\",\"arguments\":{\"cmd\":\"touch effect\"}}\n\n",
        "data: {\"type\":\"tool_result\",\"tool\":\"run_command\",\"output\":\"effect-applied\"}\n\n",
        "data: {\"type\":\"delta\",\"text\":\"Partial response before drop\"}\n\n",
    );
    match mode {
        SseServerMode::DropConnectionCloseAfterToolAndDelta => {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{partial_events}"
            )
            .into_bytes()
        }
        SseServerMode::DropChunkedAfterToolAndDelta => {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{partial_events}\r\n",
                partial_events.len()
            )
            .into_bytes()
        }
        SseServerMode::CompleteWithDone => {
            let done = "data: {\"type\":\"done\",\"answer\":\"Complete E2E answer\",\"external_session_id\":\"ext-e2e-1\"}\n\n";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{partial_events}{done}"
            )
            .into_bytes()
        }
    }
}

async fn handle_raw_sse_connection(
    mut stream: TcpStream,
    post_count: Arc<AtomicUsize>,
    mode: SseServerMode,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let head = read_http_request(&mut stream).await?;
    let first_line = head.lines().next().unwrap_or_default();
    if first_line.starts_with("POST /v1/turns/stream") {
        post_count.fetch_add(1, Ordering::SeqCst);
    }
    let payload = build_sse_response_bytes(mode);
    stream.write_all(&payload).await?;
    stream.flush().await?;
    stream.shutdown().await?;
    Ok(())
}

const E2E_HOST_ID: &str = "e2e-ephemeral";
const E2E_HOST_PLUGIN_ID: &str = "test.acp-host.e2e";
const E2E_HOST_SERVICE: &str = "service.acp_host.e2e";

struct EphemeralTestHostPlugin {
    endpoint_url: String,
    ensure_refresh_flags: Mutex<Vec<bool>>,
}

impl EphemeralTestHostPlugin {
    fn new(addr: SocketAddr) -> Self {
        Self {
            endpoint_url: format!("http://{addr}"),
            ensure_refresh_flags: Mutex::new(Vec::new()),
        }
    }

    fn take_refresh_flags(&self) -> Vec<bool> {
        std::mem::take(
            &mut *self
                .ensure_refresh_flags
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

impl PluginInstance for EphemeralTestHostPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: E2E_HOST_PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![E2E_HOST_SERVICE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(E2E_HOST_SERVICE)?;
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
            match method {
                "ensure_endpoint" => {
                    let req: EnsureAcpEndpointReq = input.parse_json()?;
                    self.ensure_refresh_flags
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(req.force_refresh);
                    Payload::json(&AcpHostEndpoint {
                        host_id: E2E_HOST_ID.to_owned(),
                        endpoint_url: self.endpoint_url.clone(),
                        headers: BTreeMap::new(),
                        ephemeral: true,
                    })
                }
                "peek_endpoint" => Payload::json(&Value::Null),
                other => Err(KernelError::plugin("unknown_method", other)),
            }
        })
    }
}

struct TurnEventObserverPlugin {
    events_seen: Mutex<Vec<(String, Value)>>,
}

impl TurnEventObserverPlugin {
    fn new() -> Self {
        Self {
            events_seen: Mutex::new(Vec::new()),
        }
    }

    fn take_events(&self) -> Vec<(String, Value)> {
        std::mem::take(
            &mut *self
                .events_seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }
}

impl PluginInstance for TurnEventObserverPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "test.turn-event-observer".to_owned(),
            version: "0.1.0".to_owned(),
            provides: Vec::new(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe(topics::AGENT_DONE)?;
            ctx.subscribe(topics::AGENT_TOOL_CALL)?;
            ctx.subscribe(topics::AGENT_TOOL_RESULT)?;
            ctx.subscribe(topics::AGENT_DELTA)?;
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        data: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        let topic = topic.to_owned();
        Box::pin(async move {
            let parsed = data.parse_json::<Value>().unwrap_or(Value::Null);
            self.events_seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((topic, parsed));
            Ok(())
        })
    }
}

async fn setup_e2e_acp_kernel(
    addr: SocketAddr,
) -> Result<(Kernel, Arc<EphemeralTestHostPlugin>, Arc<TurnEventObserverPlugin>), Box<dyn Error>> {
    let (kernel, _) = boot_full_kernel(None).await?;
    let host_plugin = Arc::new(EphemeralTestHostPlugin::new(addr));
    let observer = Arc::new(TurnEventObserverPlugin::new());
    kernel
        .register_plugin(
            Arc::clone(&host_plugin) as Arc<dyn PluginInstance>,
            Payload::empty(),
        )
        .await?;
    kernel
        .register_plugin(
            Arc::clone(&observer) as Arc<dyn PluginInstance>,
            Payload::empty(),
        )
        .await?;
    let _: Value = call_json(
        &kernel,
        services::ACP_REMOTE,
        "register_host",
        &RegisterAcpHostReq {
            host: AcpHostDescriptor {
                id: E2E_HOST_ID.to_owned(),
                plugin_id: E2E_HOST_PLUGIN_ID.to_owned(),
                service: E2E_HOST_SERVICE.to_owned(),
                label: "E2E Ephemeral Host".to_owned(),
                icon: "cloud".to_owned(),
                description: "Real TCP SSE test host".to_owned(),
                connection_id: None,
                kind: AcpHostKind::OnDemand,
                priority: 95,
                enabled: true,
                readiness: AcpHostReadiness::Ready,
                status_detail: None,
                config_fields: Vec::new(),
                actions: Vec::new(),
            },
        },
    )
    .await?;
    let cfg = AcpRemoteConfig {
        active_host_id: E2E_HOST_ID.to_owned(),
        idle_timeout_secs: 300,
        mcp_public_base_url: Some("http://127.0.0.1:9999".to_owned()),
        ..AcpRemoteConfig::default()
    };
    let _: Value = call_json(&kernel, services::ACP_REMOTE, "set_config", &cfg).await?;
    Ok((kernel, host_plugin, observer))
}

fn claude_acp_model() -> ModelConfig {
    ModelConfig {
        provider: "acp:claude".to_owned(),
        model: "claude".to_owned(),
        base_url: None,
        api_key: None,
        max_tokens: None,
        reasoning_effort: None,
        account_id: None,
        permission_mode: None,
    }
}

async fn count_mcp_tokens(kernel: &Kernel) -> Result<usize, Box<dyn Error>> {
    let res: KvListRes = call_json(
        kernel,
        services::STORAGE,
        "kv_list",
        &KvListReq {
            namespace: "mcp_turn_tokens".to_owned(),
            prefix: String::new(),
        },
    )
    .await?;
    Ok(res.entries.len())
}

fn sample_direct_turn(session_id: &str) -> ExternalTurnReq {
    ExternalTurnReq {
        session_id: session_id.to_owned(),
        turn_id: 1,
        prompt: "run one side effect".to_owned(),
        images: Vec::new(),
        system_prompt: None,
        fresh: true,
        model_config: claude_acp_model(),
    }
}

async fn run_e2e_loop_turn(
    kernel: &Kernel,
    session_id: &str,
    prompt: &str,
) -> Result<TurnRes, Box<dyn Error>> {
    let _: SessionMeta = call_json(
        kernel,
        services::SESSION,
        "create_session",
        &CreateSessionReq {
            id: session_id.to_owned(),
            title: session_id.to_owned(),
        },
    )
    .await?;
    call_json(
        kernel,
        services::LOOP,
        "run_turn",
        &RunTurnReq {
            session_id: session_id.to_owned(),
            prompt: prompt.to_owned(),
            images: Vec::new(),
            attachments: Vec::new(),
            model_config: claude_acp_model(),
            max_steps: 4,
            step_budget: None,
            supports_vision: None,
            context_window: None,
        },
    )
    .await
}

#[tokio::test]
async fn acp_remote_real_http_stream_drop_never_replays_post_or_marks_complete()
-> Result<(), Box<dyn Error>> {
    let server =
        MockSseProxyServer::start(SseServerMode::DropConnectionCloseAfterToolAndDelta).await?;
    let (kernel, host_plugin, observer) = setup_e2e_acp_kernel(server.addr).await?;

    let direct_req = sample_direct_turn("e2e-direct-drop");
    let direct_res = kernel
        .call_service(
            services::ACP_REMOTE,
            "run_external_turn",
            Payload::json(&direct_req)?,
        )
        .await;
    assert!(direct_res.is_err());
    assert_eq!(server.posts(), 1);
    assert_eq!(host_plugin.take_refresh_flags(), vec![false]);
    let direct_events = observer.take_events();
    assert!(direct_events.iter().any(|(t, _)| t == topics::AGENT_TOOL_CALL));
    assert!(direct_events.iter().any(|(t, _)| t == topics::AGENT_TOOL_RESULT));
    assert!(direct_events.iter().all(|(t, _)| t != topics::AGENT_DONE));
    assert_eq!(count_mcp_tokens(&kernel).await?, 0);

    server.reset_posts();
    server.set_mode(SseServerMode::DropChunkedAfterToolAndDelta);
    let direct_req = ExternalTurnReq { turn_id: 2, ..direct_req };
    let chunked_res = kernel
        .call_service(
            services::ACP_REMOTE,
            "run_external_turn",
            Payload::json(&direct_req)?,
        )
        .await;
    assert!(chunked_res.is_err());
    assert_eq!(server.posts(), 1);
    assert_eq!(host_plugin.take_refresh_flags(), vec![false]);
    assert!(observer.take_events().iter().all(|(t, _)| t != topics::AGENT_DONE));
    assert_eq!(count_mcp_tokens(&kernel).await?, 0);
    Ok(())
}

#[tokio::test]
async fn acp_remote_real_http_loop_turn_drop_fails_without_replay_or_completion()
-> Result<(), Box<dyn Error>> {
    let server =
        MockSseProxyServer::start(SseServerMode::DropConnectionCloseAfterToolAndDelta).await?;
    let (kernel, host_plugin, observer) = setup_e2e_acp_kernel(server.addr).await?;
    let loop_turn = run_e2e_loop_turn(&kernel, "e2e-loop-drop", "execute tool once").await?;
    assert!(matches!(loop_turn.phase, LoopPhase::Failed { .. }));
    assert_eq!(server.posts(), 1);
    assert_eq!(host_plugin.take_refresh_flags(), vec![false]);
    let loop_events = observer.take_events();
    let done_payloads: Vec<&Value> = loop_events
        .iter()
        .filter(|(t, _)| t == topics::AGENT_DONE)
        .map(|(_, data)| data)
        .collect();
    assert_eq!(done_payloads.len(), 1);
    assert_eq!(done_payloads[0]["error_code"], "acp_stream_incomplete");
    assert!(done_payloads[0].get("answer").is_none());
    let events: GetEventsRes = call_json(
        &kernel,
        services::SESSION,
        "get_events",
        &GetEventsReq {
            session_id: "e2e-loop-drop".to_owned(),
            after_seq: 0,
            limit: None,
        },
    )
    .await?;
    assert!(events.events.iter().any(|ev| ev.kind == "error"));
    assert!(events.events.iter().all(|ev| ev.kind != "assistant_message"));
    assert_eq!(count_mcp_tokens(&kernel).await?, 0);
    Ok(())
}

#[tokio::test]
async fn acp_remote_real_http_clean_done_stream_completes_turn() -> Result<(), Box<dyn Error>> {
    let server = MockSseProxyServer::start(SseServerMode::CompleteWithDone).await?;
    let (kernel, host_plugin, observer) = setup_e2e_acp_kernel(server.addr).await?;
    let turn = run_e2e_loop_turn(&kernel, "e2e-clean-done", "finish cleanly").await?;
    assert_eq!(
        turn.phase,
        LoopPhase::Completed {
            answer: "Complete E2E answer".to_owned()
        }
    );
    assert_eq!(server.posts(), 1);
    assert_eq!(host_plugin.take_refresh_flags(), vec![false]);
    let seen = observer.take_events();
    assert!(seen.iter().any(|(t, data)| {
        t == topics::AGENT_DONE
            && data.get("answer").and_then(Value::as_str) == Some("Complete E2E answer")
            && data.get("error").is_none()
    }));
    assert_eq!(count_mcp_tokens(&kernel).await?, 0);
    Ok(())
}

fn pr4_temp_db_path() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "nacho-pr4-e2e-{}-{nanos}.sqlite",
        std::process::id()
    ))
}

fn cleanup_db(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{}-wal", path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", path.display()));
}

async fn spawn_pr4_version_server(installed: &'static str)
-> Result<(SocketAddr, Arc<AtomicUsize>, Arc<AtomicUsize>), Box<dyn Error>> {
    use axum::Json;
    use axum::routing::{get, post};

    let version_checks = Arc::new(AtomicUsize::new(0));
    let update_calls = Arc::new(AtomicUsize::new(0));
    let checks_ref = Arc::clone(&version_checks);
    let updates_ref = Arc::clone(&update_calls);
    let app = axum::Router::new()
        .route("/latest", get(|| async { Json(json!({ "version": "2.0.0" })) }))
        .route(
            "/v1/versions/check",
            post(move || {
                let c = Arc::clone(&checks_ref);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Json(AcpProxyVersionsCheckRes {
                        versions: vec![AcpProxyInstalledVersion {
                            harness_id: "pr4-cli".to_owned(),
                            installed: true,
                            version: Some(installed.to_owned()),
                            detail: Some(installed.to_owned()),
                        }],
                    })
                }
            }),
        )
        .route(
            "/v1/update",
            post(move || {
                let u = Arc::clone(&updates_ref);
                async move {
                    u.fetch_add(1, Ordering::SeqCst);
                    Json(AcpProxyUpdateRes {
                        harness_id: "pr4-cli".to_owned(),
                        installed: true,
                        installed_version: Some("2.0.0".to_owned()),
                        detail: Some("2.0.0".to_owned()),
                        output: Some("reinstalled".to_owned()),
                    })
                }
            }),
        );
    let addr = spawn_router(app).await?;
    Ok((addr, version_checks, update_calls))
}

fn pr4_test_harness(base_url: &str) -> AcpHarnessProfile {
    AcpHarnessProfile {
        id: "pr4-cli".to_owned(),
        plugin_id: None,
        label: "PR4 CLI".to_owned(),
        icon: None,
        description: "Test CLI".to_owned(),
        command: "pr4-cli".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::CliJsonStream,
        priority: 80,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: None,
        update: Some(AcpHarnessUpdateSpec {
            version_args: vec!["--version".to_owned()],
            latest_source: Some(AcpLatestVersionSource::JsonHttp {
                url: format!("{base_url}/latest"),
                pointer: "/version".to_owned(),
            }),
            update_command: Some("upgrade-pr4-cli".to_owned()),
        }),
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

async fn kv_put(kernel: &Kernel, ns: &str, key: &str, value: Value) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_put",
        &KvPutReq {
            namespace: ns.to_owned(),
            key: key.to_owned(),
            value,
        },
    )
    .await?;
    Ok(())
}

async fn kv_get(kernel: &Kernel, ns: &str, key: &str) -> Result<Option<Value>, Box<dyn Error>> {
    let res: KvGetRes = call_json(
        kernel,
        services::STORAGE,
        "kv_get",
        &KvGetReq {
            namespace: ns.to_owned(),
            key: key.to_owned(),
        },
    )
    .await?;
    Ok(res.value)
}

async fn seed_pr4_acp_and_updater(kernel: &Kernel, base_url: &str) -> Result<(), Box<dyn Error>> {
    let cfg = AcpRemoteConfig {
        active_host_id: "http".to_owned(),
        idle_timeout_secs: 300,
        static_http: AcpStaticEndpointConfig {
            endpoint_url: base_url.to_owned(),
            bearer_token: String::new(),
            extra_headers: BTreeMap::new(),
        },
        custom_harnesses: vec![pr4_test_harness(base_url)],
        ..AcpRemoteConfig::default()
    };
    let _: Value = call_json(kernel, services::ACP_REMOTE, "set_config", &cfg).await?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let stuck = BTreeMap::from([(
        "http:pr4-cli".to_owned(),
        AcpHarnessVersionStatus {
            harness_id: "pr4-cli".to_owned(),
            host_id: "http".to_owned(),
            installed: true,
            installed_version: Some("1.5.0".to_owned()),
            latest_version: Some("2.0.0".to_owned()),
            update_available: true,
            phase: AcpUpdatePhase::Updating,
            message: Some("Updating PR4 CLI...".to_owned()),
            checked_at_ms: Some(now_ms),
            updated_at_ms: None,
        },
    )]);
    kv_put(
        kernel,
        "acp_remote",
        "version_statuses",
        serde_json::to_value(&stuck)?,
    )
    .await
}

async fn seed_pr4_orphan_statuses(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    for id in [
        "auth-start",
        "harness-install",
        "integrations-list",
        "list-models",
    ] {
        kv_put(
            kernel,
            "loop_status",
            id,
            json!({
                "running": true,
                "external": true,
                "step": 0,
                "detail": "Waking Boat.dev VM..."
            }),
        )
        .await?;
    }
    Ok(())
}

async fn seed_pr4_genuine_session(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let _: SessionMeta = call_json(
        kernel,
        services::SESSION,
        "create_session",
        &CreateSessionReq {
            id: "real-session-pr4".to_owned(),
            title: "Genuine Running Thread".to_owned(),
        },
    )
    .await?;
    let cp = LoopCheckpoint {
        session_id: "real-session-pr4".to_owned(),
        turn_id: 1,
        step: 2,
        max_steps: 20,
        phase: LoopPhase::PendingModel,
        messages: Vec::new(),
        drop_on_compaction_indices: Vec::new(),
        model_config: claude_acp_model(),
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    };
    let _: Value = call_json(
        kernel,
        services::SESSION,
        "save_checkpoint",
        &CheckpointSaveReq {
            session_id: "real-session-pr4".to_owned(),
            checkpoint: serde_json::to_value(&cp)?,
        },
    )
    .await?;
    kv_put(kernel, "runtime_threads", "real-session-pr4", json!("cloudflare")).await?;
    kv_put(
        kernel,
        "loop_status",
        "real-session-pr4",
        json!({
            "running": true,
            "step": 2,
            "detail": "Working in Cloud...",
            "claim": "op-pr4-1"
        }),
    )
    .await
}

async fn hot_swap_plugin(kernel: &Kernel, plugin_id: &str) -> Result<(), Box<dyn Error>> {
    let req = PluginToggleReq {
        plugin_id: plugin_id.to_owned(),
    };
    let _: Value = call_json(kernel, services::KERNEL_CONTROL, "disable_plugin", &req).await?;
    let _: Value = call_json(kernel, services::KERNEL_CONTROL, "enable_plugin", &req).await?;
    Ok(())
}

async fn assert_pr4_orphans_quarantined(kernel: &Kernel) -> Result<Option<Value>, Box<dyn Error>> {
    for id in [
        "auth-start",
        "harness-install",
        "integrations-list",
        "list-models",
    ] {
        assert!(kv_get(kernel, "loop_status", id).await?.is_none());
        let quarantined = kv_get(kernel, "loop_status_quarantine", id).await?;
        assert_eq!(
            quarantined
                .as_ref()
                .and_then(|v| v.get("reason"))
                .and_then(Value::as_str),
            Some("legacy_orphan_synthetic_status")
        );
    }
    let genuine = kv_get(kernel, "loop_status", "real-session-pr4").await?;
    assert_eq!(
        genuine
            .as_ref()
            .and_then(|v| v.get("running"))
            .and_then(Value::as_bool),
        Some(true)
    );
    Ok(genuine)
}

#[tokio::test]
async fn pr4_restart_and_hot_swap_migrates_orphans_clears_updater_and_skips_reinstall()
-> Result<(), Box<dyn Error>> {
    let db = pr4_temp_db_path();
    let (addr, version_checks, update_calls) = spawn_pr4_version_server("2.0.0").await?;
    let base_url = format!("http://{addr}");

    {
        let (kernel1, _rpc1) = boot_full_kernel(Some(&db)).await?;
        seed_pr4_acp_and_updater(&kernel1, &base_url).await?;
        seed_pr4_orphan_statuses(&kernel1).await?;
        seed_pr4_genuine_session(&kernel1).await?;
    }

    let (kernel2, _rpc2) = boot_full_kernel(Some(&db)).await?;
    let genuine = assert_pr4_orphans_quarantined(&kernel2).await?;
    hot_swap_plugin(&kernel2, "nacho.durable-loop").await?;
    hot_swap_plugin(&kernel2, "nacho.acp-remote").await?;
    assert_eq!(kv_get(&kernel2, "loop_status", "real-session-pr4").await?, genuine);

    let _ = kernel2
        .emit(
            "acp_remote.auto_version_check",
            Payload::json(&json!({ "mode": "stale_status" }))?,
        )
        .await?;
    assert!(version_checks.load(Ordering::SeqCst) >= 1);
    let list: ListAcpRemoteRes =
        call_json(&kernel2, services::ACP_REMOTE, "list", &Value::Null).await?;
    let probed = list
        .version_statuses
        .iter()
        .find(|st| st.harness_id == "pr4-cli")
        .ok_or("missing pr4-cli version status")?;
    assert_eq!(probed.phase, AcpUpdatePhase::Idle);
    assert_eq!(probed.installed_version.as_deref(), Some("2.0.0"));
    assert!(!probed.update_available);

    let updated: AcpHarnessVersionStatus = call_json(
        &kernel2,
        services::ACP_REMOTE,
        "update_harness",
        &AcpHarnessAuthReq {
            harness_id: "pr4-cli".to_owned(),
        },
    )
    .await?;
    assert_eq!(updated.phase, AcpUpdatePhase::Succeeded);
    assert!(!updated.update_available);
    assert_eq!(updated.installed_version.as_deref(), Some("2.0.0"));
    assert_eq!(update_calls.load(Ordering::SeqCst), 0);

    cleanup_db(&db);
    Ok(())
}

#[cfg(unix)]
#[path = "acp_remote_e2e/reattach.rs"]
mod reattach;

#[path = "acp_remote_e2e/managed.rs"]
mod managed;
