#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};

use axum::http::{HeaderMap, HeaderValue, header};
use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpHarnessProfile, AcpMcpBinding, AcpProtocol, AcpProxyTurnReq,
};

use crate::acp_stdio;
use crate::state::ProxyState;
use crate::validate_bind_auth;

#[tokio::test]
async fn failed_version_probe_can_be_retried() {
    let cache = crate::probe_cache::ProbeCache::default();
    let key = crate::probe_cache::VersionCacheKey {
        harness_id: "test".into(),
        binary: crate::probe_pool::binary_fingerprint("test", &[]),
        args: vec![],
    };
    let failure = nacho_contracts::acp_remote::AcpProxyInstalledVersion {
        harness_id: "test".into(),
        installed: true,
        version: None,
        detail: Some("timeout".into()),
    };
    cache.put_version(key.clone(), failure).await;
    assert!(cache.get_version(&key).await.is_none());
}

#[test]
fn system_prompt_requires_a_fresh_turn_and_new_acp_session() {
    let mut req = sample_req("test", AcpProtocol::AcpStdio, AcpHarnessLaunchSpec::default());
    assert_eq!(acp_stdio::compose_prompt(&req, true), "use MCP tools only\n\ninspect tests");
    assert_eq!(acp_stdio::compose_prompt(&req, false), req.prompt);
    req.fresh = false;
    assert_eq!(acp_stdio::compose_prompt(&req, true), req.prompt);
    assert_eq!(acp_stdio::compose_prompt(&req, false), req.prompt);
}

pub(crate) fn sample_req(
    command: &str,
    protocol: AcpProtocol,
    launch: AcpHarnessLaunchSpec,
) -> AcpProxyTurnReq {
    AcpProxyTurnReq {
        question_mode: nacho_contracts::acp_remote::AcpQuestionMode::Interactive,
        session_id: "sess-1".to_owned(),
        turn_id: 2,
        prompt: "inspect tests".to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        system_prompt: Some("use MCP tools only".to_owned()),
        fresh: true,
        ephemeral: false,
        external_session_id: None,
        harness: AcpHarnessProfile {
            id: command.to_owned(),
            plugin_id: None,
            label: command.to_owned(),
            icon: None,
            description: String::new(),
            command: command.to_owned(),
            args: Vec::new(),
            protocol,
            priority: 100,
            disable_default_tools: true,
            enabled: true,
            launch,
            auth: None,
            update: None,
            models: Vec::new(),
            fast_models: Vec::new(),
            model_labels: BTreeMap::new(),
            model_flag: None,
            model_reasoning_levels: BTreeMap::new(),
        },
        mcp: Some(AcpMcpBinding {
            url: "https://worker.example.com/sessions/sess-1/mcp".to_owned(),
            token: "nmcp_secret".to_owned(),
            server_name: "nacho".to_owned(),
        }),
        idle_timeout_secs: 300,
        model: None,
        reasoning_effort: None,
        reasoning_effort_value: None,
        service_tier: None,
        model_config_id: None,
        thought_config_id: None,
        permission_mode: nacho_contracts::llm::PermissionMode::FullAccess,
        mode_config_id: None,
        available_modes: Vec::new(),
    }
}

#[test]
fn bind_auth_guard_rejects_unauthenticated_non_loopback() {
    let all = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    assert!(validate_bind_auth(all, None, false).is_err());
    assert!(validate_bind_auth(all, Some("   "), false).is_err());
    assert!(validate_bind_auth(all, Some("secret"), false).is_ok());
    assert!(validate_bind_auth(all, None, true).is_ok());
    assert!(validate_bind_auth(lo, None, false).is_ok());
}

const MOCK_LOOPBACK_SERVER_SCRIPT: &str = r#"from http.server import BaseHTTPRequestHandler, HTTPServer
done = False
class H(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_GET(self):
        global done
        if self.path.startswith("/auth/callback?code=ok"):
            self.send_response(302)
            self.send_header("Location", "/success?ok=1")
            self.end_headers()
        elif self.path.startswith("/success?ok=1"):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"ok")
            done = True
        else:
            self.send_response(404)
            self.end_headers()
srv = HTTPServer(("127.0.0.1", 0), H)
port = srv.server_port
print(f"https://auth.example.test/oauth?redirect_uri=http%3A%2F%2F127.0.0.1%3A{port}%2Fauth%2Fcallback", flush=True)
while not done:
    srv.handle_request()
print("Logged in as dev@example.com", flush=True)
"#;

#[tokio::test]
async fn loopback_callback_follows_local_success_redirect_and_signs_in() {
    use nacho_contracts::acp_remote::{
        AcpAuthChallengeKind, AcpAuthState, AcpHarnessAuthSpec, AcpProxyAuthStartReq,
    };

    let harness = AcpHarnessProfile {
        id: "mock-loopback".to_owned(),
        plugin_id: None,
        label: "Mock Loopback".to_owned(),
        icon: None,
        description: String::new(),
        command: "python3".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 95,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::AwaitApproval,
            login_args: vec![
                "-u".to_owned(),
                "-c".to_owned(),
                MOCK_LOOPBACK_SERVER_SCRIPT.to_owned(),
            ],
            ..AcpHarnessAuthSpec::default()
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    };
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let started = crate::auth::start_auth(
        &state,
        AcpProxyAuthStartReq {
            harness,
            timeout_secs: Some(30),
        },
    )
    .await
    .unwrap();
    let url = started.verification_url.unwrap();
    let port_part = url
        .split("127.0.0.1%3A")
        .nth(1)
        .unwrap()
        .split("%2F")
        .next()
        .unwrap();
    let scheme = "http";
    let cb = format!("{scheme}://127.0.0.1:{port_part}/auth/callback?code=ok");
    let finished = crate::auth::respond_auth(&state, &started.attempt_id, &cb)
        .await
        .unwrap();
    assert_eq!(finished.state, AcpAuthState::SignedIn);
    assert_eq!(finished.identity.as_deref(), Some("dev@example.com"));
}

fn mock_integration_harness(id: &str, script: &str) -> AcpHarnessProfile {
    use nacho_contracts::acp_remote::{
        AcpAuthChallengeKind, AcpHarnessAuthSpec, AcpIntegrationApiSpec,
    };

    AcpHarnessProfile {
        id: id.to_owned(),
        plugin_id: None,
        label: "Mock Daemon".to_owned(),
        icon: None,
        description: String::new(),
        command: "python3".to_owned(),
        args: Vec::new(),
        protocol: AcpProtocol::AcpStdio,
        priority: 95,
        disable_default_tools: true,
        enabled: true,
        launch: AcpHarnessLaunchSpec::default(),
        auth: Some(AcpHarnessAuthSpec {
            challenge_kind: AcpAuthChallengeKind::AwaitApproval,
            integration_api: Some(AcpIntegrationApiSpec {
                serve_args: vec!["-u".to_owned(), "-c".to_owned(), script.to_owned(), "{port}".to_owned()],
                password_env: Some("MOCK_DAEMON_PASSWORD".to_owned()),
                basic_user: Some("mock".to_owned()),
                list_path: "/api/integration".to_owned(),
                connect_key_path: "/api/integration/{integration_id}/connect/key".to_owned(),
                connect_oauth_path: "/api/integration/{integration_id}/connect/oauth".to_owned(),
                poll_oauth_path: "/api/integration/{integration_id}/connect/oauth/{attempt_id}".to_owned(),
                complete_oauth_path: "/api/integration/{integration_id}/connect/oauth/{attempt_id}/complete".to_owned(),
                delete_credential_path: "/api/credential/{credential_id}".to_owned(),
            }),
            ..AcpHarnessAuthSpec::default()
        }),
        update: None,
        models: Vec::new(),
        fast_models: Vec::new(),
        model_labels: BTreeMap::new(),
        model_flag: None,
        model_reasoning_levels: BTreeMap::new(),
    }
}

#[tokio::test]
async fn integration_daemon_recovers_from_hung_first_probe_and_dead_handle() {
    let script = r#"
import base64, json, os, socket, sys
port = int(sys.argv[1])
pw = os.environ.get("MOCK_DAEMON_PASSWORD", "")
expected = "Basic " + base64.b64encode(f"mock:{pw}".encode()).decode()
srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", port))
srv.listen(8)
count = 0
held = []
while True:
    conn, _ = srv.accept()
    count += 1
    data = conn.recv(4096).decode("utf-8", "ignore")
    if count == 1:
        held.append(conn)
        continue
    if expected not in data:
        body = json.dumps({"error": "unauthorized"}).encode()
        resp = b"HTTP/1.0 401 Unauthorized\r\nContent-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body
    else:
        body = json.dumps({"data": [{"id": "demo", "name": "Demo", "methods": [{"type": "key"}], "connections": []}]}).encode()
        resp = b"HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: " + str(len(body)).encode() + b"\r\n\r\n" + body
    conn.sendall(resp)
    conn.close()
"#;
    let harness = mock_integration_harness("mock-hang-first", script);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let res = crate::integrations::list_integrations(&state, &harness)
        .await
        .unwrap();
    assert!(res.installed);
    assert_eq!(res.integrations.len(), 1);
    assert_eq!(res.integrations[0].id, "demo");
    {
        let mut daemons = state.integration_daemons.lock().await;
        if let Some(d) = daemons.get_mut("mock-hang-first") {
            let _ = d.child.kill().await;
        }
    }
    let repaired = crate::integrations::list_integrations(&state, &harness)
        .await
        .unwrap();
    assert_eq!(repaired.integrations.len(), 1);
}

fn mock_acp_turn_req(
    session_id: &str,
    label: &str,
    command: &str,
    args: Vec<String>,
) -> AcpProxyTurnReq {
    AcpProxyTurnReq {
        question_mode: Default::default(),
        session_id: session_id.to_owned(),
        turn_id: 1,
        prompt: "hi".to_owned(),
        audio: Vec::new(),
        images: Vec::new(),
        system_prompt: None,
        fresh: true,
        ephemeral: false,
        external_session_id: None,
        harness: AcpHarnessProfile {
            id: label.to_ascii_lowercase().replace(' ', "-"),
            plugin_id: None,
            label: label.to_owned(),
            icon: None,
            description: String::new(),
            command: command.to_owned(),
            args,
            protocol: AcpProtocol::AcpStdio,
            priority: 100,
            disable_default_tools: false,
            enabled: true,
            launch: AcpHarnessLaunchSpec::default(),
            auth: None,
            update: None,
            models: Vec::new(),
            fast_models: Vec::new(),
            model_labels: BTreeMap::new(),
            model_flag: None,
            model_reasoning_levels: BTreeMap::new(),
        },
        mcp: None,
        idle_timeout_secs: 300,
        model: None,
        reasoning_effort: None,
        reasoning_effort_value: None,
        service_tier: None,
        model_config_id: None,
        thought_config_id: None,
        permission_mode: nacho_contracts::llm::PermissionMode::FullAccess,
        mode_config_id: None,
        available_modes: Vec::new(),
    }
}

#[tokio::test]
async fn acp_stdio_auto_retries_after_hung_initialize_and_reports_stderr() {
    use tokio::sync::{mpsc, oneshot};

    let marker = std::env::temp_dir().join(format!(
        "nacho-acp-retry-{}.flag",
        crate::state::random_hex_secret().unwrap()
    ));
    let script = format!(
        r#"
import json, os, sys, time
flag = {:?}
if not os.path.exists(flag):
    open(flag, "w").write("1")
    sys.stderr.write("first boot stalled\n")
    sys.stderr.flush()
    time.sleep(30)
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc": "2.0", "id": i, "result": {{}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc": "2.0", "id": i, "result": {{"sessionId": "ext-recovered"}}}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({{"jsonrpc": "2.0", "method": "session/update", "params": {{"update": {{"sessionUpdate": "agent_message_chunk", "content": {{"text": "recovered"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc": "2.0", "id": i, "result": {{"stopReason": "end_turn"}}}}), flush=True)
"#,
        marker.to_string_lossy()
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = mock_acp_turn_req(
        "sess-retry-1",
        "Mock ACP",
        "python3",
        vec!["-u".to_owned(), "-c".to_owned(), script],
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_cancel_tx, cancel_rx) = oneshot::channel();
    let timeouts = crate::acp_stdio::AcpTimeouts {
        handshake: std::time::Duration::from_secs(1),
        prompt_idle: std::time::Duration::from_secs(5),
    };
    let answer =
        crate::acp_stdio::run_acp_stdio_with_timeouts(&state, &req, &tx, cancel_rx, timeouts)
            .await
            .unwrap();
    let _ = std::fs::remove_file(&marker);
    assert_eq!(answer.answer, "recovered");
    let mut saw_restart = false;
    while let Ok(val) = rx.try_recv() {
        if val.get("detail").and_then(serde_json::Value::as_str) == Some("Restarting Mock ACP...") {
            saw_restart = true;
        }
    }
    assert!(saw_restart);
}

#[tokio::test]
async fn authenticated_drain_waits_for_turn_and_excludes_new_work() {
    let state = ProxyState::try_new(Some("test".to_owned()), 60, false).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer test"));
    let req = sample_req("test", AcpProtocol::CliJsonStream, AcpHarnessLaunchSpec::default());
    let (tx, _rx) = tokio::sync::oneshot::channel();
    let reader = state.register_turn(&req, tx).await;
    let drain = || crate::drain::begin(axum::extract::State(state.clone()), headers.clone());
    assert_eq!(drain().await.status(), 409);
    assert!(state.admission.try_read().is_ok());
    state.clear_turn(&req).await;
    drop(reader);
    let in_flight = state.admission.read().await;
    assert_eq!(drain().await.status(), 409);
    drop(in_flight);
    assert_eq!(drain().await.status(), 204);
    assert!(state.admission.try_read().is_err());
}

#[tokio::test]
async fn acp_prompt_disconnect_before_first_frame_never_repeats_side_effect() {
    let marker = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    let script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg["method"] == "session/prompt":
        with open(sys.argv[1], "a") as f:
            f.write("executed\n")
        break
    print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{"sessionId":"test"}}), flush=True)
"#;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = mock_acp_turn_req(
        "disconnect",
        "Test",
        "python3",
        vec!["-c".into(), script.into(), marker.display().to_string()],
    );
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_cancel, cancel_rx) = tokio::sync::oneshot::channel();
    assert!(
        acp_stdio::run_acp_stdio(&state, &req, &tx, cancel_rx)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "executed\n");
    std::fs::remove_file(marker).unwrap();
}

mod agent_only;
mod catalog;
mod compaction;
#[cfg(unix)]
mod events;
#[cfg(unix)]
mod interactions;
mod mcp_long_command;
#[cfg(unix)]
mod pause;
#[cfg(unix)]
mod prompt_steering;
mod questions;
#[cfg(unix)]
mod reconnect;
mod standby_pool;
#[cfg(unix)]
mod steering;

#[tokio::test]
async fn acp_prompts_prefix_only_session_new_not_open_or_loaded_sessions() {
    let script = r#"
import sys, json
phase = ""
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method")
    result = {}
    if method in ("session/new", "session/load"):
        phase = method
        result = {"sessionId":"ext"}
    elif method == "session/prompt":
        text = phase + ":" + msg["params"]["prompt"][0]["text"]
        update = {"sessionUpdate":"agent_message_chunk","content":{"text":text}}
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"ext","update":update}}))
        result = {"stopReason":"end_turn"}
        phase = "open"
    print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":result}), flush=True)
"#;
    let mut req = mock_acp_turn_req("reuse", "Mock", "python3", vec!["-uc".into(), script.into()]);
    req.system_prompt = Some("rules".into());
    let state = ProxyState::try_new(None, 300, false).unwrap();
    for expected in ["session/new:rules\n\nhi", "open:hi", "session/load:hi"] {
        if req.turn_id == 3 {
            drop(state.take_warm_acp(&req.session_id).await);
        }
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (_cancel, rx) = tokio::sync::oneshot::channel();
        let answer = acp_stdio::run_acp_stdio(&state, &req, &tx, rx).await.unwrap();
        assert_eq!(answer.answer, expected);
        req.fresh = false;
        req.turn_id += 1;
    }
}
