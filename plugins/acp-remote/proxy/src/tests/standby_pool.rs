use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::to_bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpMcpBinding, AcpMcpDelivery, AcpProtocol, AcpProxyTurnReq,
};
use nacho_contracts::llm::{CompleteRes, PermissionMode};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::sample_req;
use crate::acp_stdio;
use crate::standby_pool::{StandbyLaunchSpec, StandbyProcess};
use crate::state::ProxyState;
use crate::thread_rpc;

fn temp_file(prefix: &str, ext: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}.{ext}",
        crate::state::random_hex_secret().unwrap()
    ))
}

fn acp_logging_script(log_path: &Path) -> String {
    format!(
        r#"
import json, os, sys
log_path = {:?}
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    with open(log_path, "a") as f:
        f.write(f"{{os.getpid()}}:{{m}}\n")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"sessionId":f"sid-{{os.getpid()}}"}}}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":f"pid:{{os.getpid()}}"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"stopReason":"end_turn"}}}}), flush=True)
    elif m in ("session/close", "session/delete"):
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
"#,
        log_path.to_string_lossy()
    )
}

fn rpc_logging_script(log_path: &Path) -> String {
    format!(
        r#"
import json, os, sys
log_path = {:?}
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    with open(log_path, "a") as f:
        f.write(f"{{os.getpid()}}:{{m}}\n")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "notifications/initialized":
        pass
    elif m == "thread/start":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"thread":{{"id":f"thr-{{os.getpid()}}"}}}}}}), flush=True)
    elif m == "turn/start":
        print(json.dumps({{"method":"item/agentMessage/delta","params":{{"delta":f"pid:{{os.getpid()}}"}}}}), flush=True)
        print(json.dumps({{"method":"turn/completed"}}), flush=True)
"#,
        log_path.to_string_lossy()
    )
}

fn acp_turn_req(harness_id: &str, session_id: &str, script: String) -> AcpProxyTurnReq {
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".to_owned(), "-c".to_owned(), script],
        ephemeral_env: BTreeMap::from([("EPHEMERAL_FLAG".to_owned(), "yes".to_owned())]),
        disable_tools_env: BTreeMap::from([(
            "TOOL_ALLOW".to_owned(),
            "[\"{mcp_server}_*\"]".to_owned(),
        )]),
        mcp_delivery: AcpMcpDelivery::AcpSessionServers,
        ..AcpHarnessLaunchSpec::default()
    };
    let mut req = sample_req("python3", AcpProtocol::AcpStdio, launch);
    req.harness.id = harness_id.to_owned();
    req.session_id = session_id.to_owned();
    req.mcp = Some(AcpMcpBinding {
        url: format!("https://worker.example.com/sessions/{session_id}/mcp"),
        token: format!("tok-{session_id}"),
        server_name: "nacho".to_owned(),
    });
    req
}

fn rpc_turn_req(harness_id: &str, session_id: &str, script: String) -> AcpProxyTurnReq {
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".to_owned(), "-c".to_owned(), script],
        ephemeral_env: BTreeMap::from([("RPC_EPH".to_owned(), "1".to_owned())]),
        ..AcpHarnessLaunchSpec::default()
    };
    let mut req = sample_req("python3", AcpProtocol::JsonRpcThreadStream, launch);
    req.harness.id = harness_id.to_owned();
    req.session_id = session_id.to_owned();
    req.mcp = None;
    req
}

async fn run_acp_collect(
    state: &ProxyState,
    req: &AcpProxyTurnReq,
) -> (String, Vec<Value>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_cancel, cancel_rx) = oneshot::channel();
    let answer = acp_stdio::run_acp_stdio(state, req, &tx, cancel_rx)
        .await
        .unwrap();
    let mut events = Vec::new();
    while let Ok(val) = rx.try_recv() {
        events.push(val);
    }
    (answer, events)
}

async fn run_complete_text(state: &ProxyState, req: AcpProxyTurnReq) -> String {
    let resp = crate::complete::handle(State(state.clone()), HeaderMap::new(), Json(req)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = to_bytes(resp.into_body(), 8192).await.unwrap();
    let res: CompleteRes = serde_json::from_slice(&bytes).unwrap();
    res.content
}

fn acp_spec_for(req: &AcpProxyTurnReq) -> StandbyLaunchSpec {
    let args = acp_stdio::full_args(&req.harness);
    let match_key = acp_stdio::acp_match_key(req, &args);
    acp_stdio::build_acp_standby_spec(req, &args, &match_key, Duration::from_secs(10)).unwrap()
}

fn count_log_events(path: &Path, pid: u32, method: &str) -> usize {
    let needle = format!("{pid}:{method}");
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter(|line| *line == needle)
        .count()
}

#[cfg(target_os = "linux")]
async fn wait_pid_reaped(pid: u32) {
    let proc_path = PathBuf::from(format!("/proc/{pid}"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while proc_path.exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "pid {pid} still alive or zombie"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[tokio::test]
async fn acp_standby_skips_initialize_and_replenishes_for_new_threads() {
    let log_path = temp_file("nacho-acp-standby", "log");
    let script = acp_logging_script(&log_path);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req_a = acp_turn_req("acp-standby-a", "sess-a", script.clone());
    let spec = acp_spec_for(&req_a);

    let (ans_a, events_a) = run_acp_collect(&state, &req_a).await;
    assert!(ans_a.starts_with("pid:"));
    assert!(events_a.iter().any(|v| {
        v.get("detail")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("Initializing"))
    }));

    let standby_pid = state
        .standby_procs
        .wait_ready(&spec.key, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(count_log_events(&log_path, standby_pid, "initialize"), 1);

    let req_b = acp_turn_req("acp-standby-a", "sess-b", script);
    let (ans_b, events_b) = run_acp_collect(&state, &req_b).await;
    assert_eq!(ans_b, format!("pid:{standby_pid}"));
    assert!(!events_b.iter().any(|v| {
        v.get("detail")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("Initializing"))
    }));
    assert_eq!(count_log_events(&log_path, standby_pid, "initialize"), 1);
    assert_eq!(count_log_events(&log_path, standby_pid, "session/new"), 1);

    let next_pid = state
        .standby_procs
        .wait_ready(&spec.key, Duration::from_secs(5))
        .await
        .unwrap();
    assert_ne!(next_pid, standby_pid);

    state.shutdown().await;
    let _ = std::fs::remove_file(&log_path);
}

#[tokio::test]
async fn acp_standby_skips_initialize_for_ephemeral_complete() {
    let log_path = temp_file("nacho-acp-eph-standby", "log");
    let script = format!(
        r#"
import json, os, sys
assert os.environ.get("EPHEMERAL_FLAG") == "yes"
assert not os.environ.get("NACHO_MCP_TOKEN")
with open({:?}, "a") as f:
    f.write(f"{{os.getpid()}}:boot\n")
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"sessionId":"eph-1"}}}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":f"pid:{{os.getpid()}}"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"stopReason":"end_turn"}}}}), flush=True)
    elif m in ("session/close", "session/delete"):
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
"#,
        log_path.to_string_lossy()
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = acp_turn_req("acp-eph-h", "eph-1", script);
    let first = run_complete_text(&state, req.clone()).await;
    assert!(first.starts_with("pid:"));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let standby_pid = loop {
        if let Some(pid) = state.standby_procs.ready_pid_for_harness("acp-eph-h").await {
            break pid;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(15)).await;
    };

    let second = run_complete_text(&state, req).await;
    assert_eq!(second, format!("pid:{standby_pid}"));

    state.shutdown().await;
    let _ = std::fs::remove_file(&log_path);
}

#[tokio::test]
async fn acp_broken_standby_falls_back_transparently_to_cold_spawn() {
    let good_script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"sessionId":"ok-1"}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"cold-ok"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"stopReason":"end_turn"}}), flush=True)
    elif m in ("session/close", "session/delete"):
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{}}), flush=True)
"#;
    let broken_on_new = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
    elif msg.get("method") == "session/new":
        sys.exit(0)
"#;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = acp_turn_req("acp-broken-h", "sess-broken", good_script.to_owned());
    let good_spec = acp_spec_for(&req);

    let mut broken_spec = good_spec.clone();
    broken_spec.args = vec!["-u".to_owned(), "-c".to_owned(), broken_on_new.to_owned()];
    let broken_proc = acp_stdio::spawn_and_init_standby(&broken_spec).await.unwrap();
    state
        .standby_procs
        .insert_ready_for_test(&good_spec, StandbyProcess::Acp(broken_proc))
        .await;

    let (answer, events) = run_acp_collect(&state, &req).await;
    assert_eq!(answer, "cold-ok");
    assert!(!events.iter().any(|v| {
        v.get("detail")
            .and_then(Value::as_str)
            .is_some_and(|s| s.starts_with("Restarting"))
    }));

    state.shutdown().await;
}

#[tokio::test]
async fn evict_warm_for_harness_and_upgrade_kill_matching_standby() {
    let log_a = temp_file("nacho-evict-a", "log");
    let log_b = temp_file("nacho-evict-b", "log");
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req_a = acp_turn_req("evict-a", "s1", acp_logging_script(&log_a));
    let req_b = acp_turn_req("evict-b", "s2", acp_logging_script(&log_b));
    let spec_a = acp_spec_for(&req_a);
    let spec_b = acp_spec_for(&req_b);

    state.standby_procs.schedule_replenish(spec_a.clone()).await;
    state.standby_procs.schedule_replenish(spec_b.clone()).await;
    let pid_a = state
        .standby_procs
        .wait_ready(&spec_a.key, Duration::from_secs(5))
        .await
        .unwrap();
    let pid_b = state
        .standby_procs
        .wait_ready(&spec_b.key, Duration::from_secs(5))
        .await
        .unwrap();

    state.evict_warm_for_harness("evict-a").await;
    assert_eq!(state.standby_procs.ready_pid(&spec_a.key).await, None);
    assert_eq!(state.standby_procs.ready_pid(&spec_b.key).await, Some(pid_b));
    #[cfg(target_os = "linux")]
    wait_pid_reaped(pid_a).await;

    state.evict_all_for_upgrade("other-id", "python3").await;
    assert_eq!(state.standby_procs.ready_pid(&spec_b.key).await, None);
    #[cfg(target_os = "linux")]
    wait_pid_reaped(pid_b).await;

    state.shutdown().await;
    let _ = std::fs::remove_file(&log_a);
    let _ = std::fs::remove_file(&log_b);
}

#[cfg(unix)]
fn write_executable_shim(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, body).unwrap();
    let mut perms = std::fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn standby_keys_isolate_env_cwd_args_and_protocol() {
    let shim = temp_file("nacho-bin-shim-iso", "sh");
    let log_path = temp_file("nacho-key-log-iso", "log");
    write_executable_shim(&shim, "#!/usr/bin/env sh\nexec python3 \"$@\"\n");
    let mut req = acp_turn_req("iso-h", "s1", acp_logging_script(&log_path));
    req.harness.command = shim.to_string_lossy().into_owned();
    let args = acp_stdio::full_args(&req.harness);
    let mk = acp_stdio::acp_match_key(&req, &args);
    let cwd_a = Some(PathBuf::from("/tmp"));
    let cwd_b = Some(PathBuf::from("/var"));

    let base = acp_stdio::build_acp_standby_spec_in_cwd(
        &req,
        &args,
        &mk,
        Duration::from_secs(5),
        cwd_a.clone(),
    )
    .unwrap();
    let other_cwd = acp_stdio::build_acp_standby_spec_in_cwd(
        &req,
        &args,
        &mk,
        Duration::from_secs(5),
        cwd_b,
    )
    .unwrap();
    assert_ne!(base.key, other_cwd.key);

    let mut req_env = req.clone();
    req_env.permission_mode = PermissionMode::Supervised;
    let mk_env = acp_stdio::acp_match_key(&req_env, &args);
    let other_env = acp_stdio::build_acp_standby_spec_in_cwd(
        &req_env,
        &args,
        &mk_env,
        Duration::from_secs(5),
        cwd_a.clone(),
    )
    .unwrap();
    assert_ne!(base.key, other_env.key);

    let mut other_args = args.clone();
    other_args.push("--extra".to_owned());
    let mk_args = acp_stdio::acp_match_key(&req, &other_args);
    let other_args_spec = acp_stdio::build_acp_standby_spec_in_cwd(
        &req,
        &other_args,
        &mk_args,
        Duration::from_secs(5),
        cwd_a.clone(),
    )
    .unwrap();
    assert_ne!(base.key, other_args_spec.key);

    let rpc_spec = thread_rpc::build_rpc_standby_spec_in_cwd(&req, 7430, "secret", &mk, cwd_a);
    assert_ne!(base.key, rpc_spec.key);

    let _ = std::fs::remove_file(&shim);
    let _ = std::fs::remove_file(&log_path);
}

#[cfg(unix)]
#[tokio::test]
async fn standby_binary_mtime_invalidates_and_replenish_deduplicates() {
    let shim = temp_file("nacho-bin-shim-mt", "sh");
    let log_path = temp_file("nacho-key-log-mt", "log");
    write_executable_shim(&shim, "#!/usr/bin/env sh\nexec python3 \"$@\"\n");
    let mut req = acp_turn_req("mt-h", "s1", acp_logging_script(&log_path));
    req.harness.command = shim.to_string_lossy().into_owned();
    let args = acp_stdio::full_args(&req.harness);
    let mk = acp_stdio::acp_match_key(&req, &args);
    let cwd = Some(PathBuf::from("/tmp"));

    let spec_old = acp_stdio::build_acp_standby_spec_in_cwd(
        &req,
        &args,
        &mk,
        Duration::from_secs(5),
        cwd.clone(),
    )
    .unwrap();
    let state = ProxyState::try_new(None, 300, false).unwrap();
    state
        .standby_procs
        .schedule_replenish(spec_old.clone())
        .await;
    state
        .standby_procs
        .schedule_replenish(spec_old.clone())
        .await;
    assert!(state.standby_procs.in_flight_count().await <= 1);
    let old_pid = state
        .standby_procs
        .wait_ready(&spec_old.key, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(count_log_events(&log_path, old_pid, "initialize"), 1);

    tokio::time::sleep(Duration::from_millis(25)).await;
    write_executable_shim(
        &shim,
        "#!/usr/bin/env sh\n# upgraded\nexec python3 \"$@\"\n",
    );
    let spec_new = acp_stdio::build_acp_standby_spec_in_cwd(
        &req,
        &args,
        &mk,
        Duration::from_secs(5),
        cwd,
    )
    .unwrap();
    assert_ne!(spec_old.key, spec_new.key);
    assert!(state.standby_procs.pop_acp(&spec_new.key).await.is_none());

    state.shutdown().await;
    let _ = std::fs::remove_file(&shim);
    let _ = std::fs::remove_file(&log_path);
}

#[tokio::test]
async fn authenticated_large_image_is_readable_during_rpc_turn() {
    use base64::Engine as _;

    let script = r#"
import json, pathlib, sys
for line in sys.stdin:
    msg = json.loads(line)
    method = msg["method"]
    if method == "initialize":
        print(json.dumps({"id":msg["id"],"result":{}}), flush=True)
    elif method == "thread/start":
        print(json.dumps({"id":msg["id"],"result":{"thread":{"id":"img"}}}), flush=True)
    elif method == "turn/start":
        image, audio, text = msg["params"]["input"]
        assert audio == {"type":"audio", "url":"data:audio/wav;base64,UklGRg=="}
        assert image["type"] == "localImage" and text["text"] == "inspect tests"
        assert pathlib.Path(image["path"]).read_bytes() == b"x" * (2 * 1024 * 1024)
        print(json.dumps({"method":"item/agentMessage/delta","params":{"delta":"image read"}}), flush=True)
        print(json.dumps({"method":"turn/completed"}), flush=True)
"#;
    let mut req = rpc_turn_req("rpc", "image-test", script.into());
    let mut image = super::sample_image();
    image.size_bytes = 2 * 1024 * 1024;
    image.data_base64 = base64::engine::general_purpose::STANDARD
        .encode(vec![b'x'; image.size_bytes as usize]);
    req.images.push(image);
    req.audio.push(nacho_contracts::llm::AudioAttachment {
            id: "voice".into(),
            name: "Voice message".into(),
            mime_type: "audio/wav".into(),
            size_bytes: 4,
            data_base64: "UklGRg==".into(),
            duration_ms: 10,
        });
    let state = ProxyState::try_new(Some("token".into()), 300, false).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://localhost:{port}/v1/turns/stream");
    let app = crate::router(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let client = reqwest::Client::new();
    let denied = client.post(&url).body("bad json").send().await.unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
    let response = client
        .post(url)
        .bearer_auth("token")
        .header("content-type", "application/json")
        .body(serde_json::to_vec(&req).unwrap())
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let stream = response.text().await.unwrap();
    assert!(stream.contains("image read"), "{stream}");
    server.abort();
    state.shutdown().await;
}

#[tokio::test]
async fn jsonrpc_standby_skips_initialize_and_replenishes_cleanly() {
    let log_path = temp_file("nacho-rpc-standby", "log");
    let script = rpc_logging_script(&log_path);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req_a = rpc_turn_req("rpc-standby-h", "rpc-a", script.clone());
    let mk_a = thread_rpc::rpc_match_key(&req_a, None);
    let spec = thread_rpc::build_rpc_standby_spec(&state, &req_a, &mk_a).await;

    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c1, rx1) = oneshot::channel();
    let first = thread_rpc::run_thread_rpc(&state, &req_a, &tx, rx1)
        .await
        .unwrap();
    assert!(first.starts_with("pid:"));

    let standby_pid = state
        .standby_procs
        .wait_ready(&spec.key, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(count_log_events(&log_path, standby_pid, "initialize"), 1);
    assert_eq!(
        count_log_events(&log_path, standby_pid, "notifications/initialized"),
        1
    );

    let req_b = rpc_turn_req("rpc-standby-h", "rpc-b", script);
    let (_c2, rx2) = oneshot::channel();
    let second = thread_rpc::run_thread_rpc(&state, &req_b, &tx, rx2)
        .await
        .unwrap();
    assert_eq!(second, format!("pid:{standby_pid}"));
    assert_eq!(count_log_events(&log_path, standby_pid, "initialize"), 1);
    assert_eq!(
        count_log_events(&log_path, standby_pid, "notifications/initialized"),
        1
    );
    assert_eq!(count_log_events(&log_path, standby_pid, "thread/start"), 1);

    let next_pid = state
        .standby_procs
        .wait_ready(&spec.key, Duration::from_secs(5))
        .await
        .unwrap();
    assert_ne!(next_pid, standby_pid);

    state.shutdown().await;
    let _ = std::fs::remove_file(&log_path);
}

fn rpc_mcp_turn_req(sid: &str, script: &str) -> AcpProxyTurnReq {
    let mut req = rpc_turn_req("rpc-mcp-h", sid, script.to_owned());
    req.harness.launch.mcp_delivery = AcpMcpDelivery::TemplatedArgsAndEnv {
        args: vec!["--mcp-url".to_owned(), "{mcp_url}".to_owned()],
        env: BTreeMap::from([("NACHO_MCP_TOKEN".to_owned(), "{mcp_token}".to_owned())]),
    };
    req.mcp = Some(AcpMcpBinding {
        url: format!("https://worker.example.com/sessions/{sid}/mcp"),
        token: format!("tok-{sid}"),
        server_name: "nacho".to_owned(),
    });
    req
}

const RPC_MCP_SCRIPT: &str = r#"
import json, os, sys
assert any("/internal/mcp/rpc-" in a for a in sys.argv[1:])
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{}}), flush=True)
    elif m == "thread/start":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"thread":{"id":f"t-{os.getpid()}"}}}), flush=True)
    elif m == "turn/start":
        print(json.dumps({"method":"item/agentMessage/delta","params":{"delta":f"pid:{os.getpid()}"}}), flush=True)
        print(json.dumps({"method":"turn/completed"}), flush=True)
"#;

#[tokio::test]
async fn jsonrpc_standby_supports_mcp_route_indirection() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req1 = rpc_mcp_turn_req("rpc-mcp-1", RPC_MCP_SCRIPT);
    let lb1 = state.loopback_mcp(&req1.session_id, req1.mcp.as_ref()).await;
    let spec1 = thread_rpc::build_rpc_standby_spec(
        &state,
        &req1,
        &thread_rpc::rpc_match_key(&req1, lb1.as_ref()),
    )
    .await;

    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c1, rx1) = oneshot::channel();
    let _ = thread_rpc::run_thread_rpc(&state, &req1, &tx, rx1)
        .await
        .unwrap();
    let standby_pid = state
        .standby_procs
        .wait_ready(&spec1.key, Duration::from_secs(5))
        .await
        .unwrap();

    let req2 = rpc_mcp_turn_req("rpc-mcp-2", RPC_MCP_SCRIPT);
    let (_c2, rx2) = oneshot::channel();
    let second = thread_rpc::run_thread_rpc(&state, &req2, &tx, rx2)
        .await
        .unwrap();
    assert_eq!(second, format!("pid:{standby_pid}"));

    state.shutdown().await;
}

#[tokio::test]
async fn jsonrpc_broken_standby_falls_back_transparently_to_cold_spawn() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = rpc_mcp_turn_req("rpc-broken-1", RPC_MCP_SCRIPT);
    let lb = state.loopback_mcp(&req.session_id, req.mcp.as_ref()).await;
    let spec = thread_rpc::build_rpc_standby_spec(
        &state,
        &req,
        &thread_rpc::rpc_match_key(&req, lb.as_ref()),
    )
    .await;
    let broken_script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
    elif msg.get("method") == "thread/start":
        sys.exit(0)
"#;
    let mut broken_spec = spec.clone();
    broken_spec.args[2] = broken_script.to_owned();
    let broken_proc = thread_rpc::spawn_and_init_standby(&broken_spec).await.unwrap();
    state
        .standby_procs
        .insert_ready_for_test(&spec, StandbyProcess::Rpc(broken_proc))
        .await;

    let (tx, _rx) = mpsc::unbounded_channel();
    let (_c, rx) = oneshot::channel();
    let recovered = thread_rpc::run_thread_rpc(&state, &req, &tx, rx)
        .await
        .unwrap();
    assert!(recovered.starts_with("pid:"));

    state.shutdown().await;
}

#[tokio::test]
async fn ephemeral_complete_returns_before_slow_session_delete_and_reaps_child() {
    let delete_marker = temp_file("nacho-eph-del", "txt");
    let pid_file = temp_file("nacho-eph-pid", "txt");
    let script = format!(
        r#"
import json, os, sys, time
del_marker = {:?}
pid_file = {:?}
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"sessionId":"slow-del-sid"}}}}), flush=True)
    elif m == "session/prompt":
        with open(pid_file, "w") as f:
            f.write(str(os.getpid()))
        print(json.dumps({{"jsonrpc":"2.0","method":"session/update","params":{{"update":{{"sessionUpdate":"agent_message_chunk","content":{{"text":"Fast Title"}}}}}}}}), flush=True)
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{"stopReason":"end_turn"}}}}), flush=True)
    elif m == "session/close":
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
    elif m == "session/delete":
        time.sleep(0.55)
        with open(del_marker, "w") as f:
            f.write("deleted\n")
        print(json.dumps({{"jsonrpc":"2.0","id":i,"result":{{}}}}), flush=True)
"#,
        delete_marker.to_string_lossy(),
        pid_file.to_string_lossy()
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = acp_turn_req("eph-slow-del", "eph-del-s", script);

    let start = Instant::now();
    let content = run_complete_text(&state, req).await;
    let elapsed = start.elapsed();
    assert_eq!(content, "Fast Title");
    assert!(
        elapsed < Duration::from_millis(450),
        "ephemeral complete blocked on slow session/delete: {elapsed:?}"
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while std::fs::read_to_string(&delete_marker).ok().as_deref() != Some("deleted\n") {
        assert!(
            tokio::time::Instant::now() < deadline,
            "background session/delete did not complete"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    #[cfg(target_os = "linux")]
    wait_pid_reaped(pid).await;
    #[cfg(not(target_os = "linux"))]
    let _ = pid;

    state.shutdown().await;
    let _ = std::fs::remove_file(&delete_marker);
    let _ = std::fs::remove_file(&pid_file);
}

#[tokio::test]
async fn idle_reaper_drain_and_shutdown_reap_standby_processes() {
    let log_path = temp_file("nacho-reap-standby", "log");
    let state = ProxyState::try_new(Some("tok".to_owned()), 300, false).unwrap();
    let req = acp_turn_req("reap-h", "s-reap", acp_logging_script(&log_path));
    let spec = acp_spec_for(&req);

    state.standby_procs.schedule_replenish(spec.clone()).await;
    let pid1 = state
        .standby_procs
        .wait_ready(&spec.key, Duration::from_secs(5))
        .await
        .unwrap();
    state.standby_procs.reap_idle(Duration::ZERO).await;
    assert_eq!(state.standby_procs.ready_count().await, 0);
    #[cfg(target_os = "linux")]
    wait_pid_reaped(pid1).await;

    state.standby_procs.schedule_replenish(spec.clone()).await;
    let pid2 = state
        .standby_procs
        .wait_ready(&spec.key, Duration::from_secs(5))
        .await
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok"));
    assert_eq!(
        crate::drain::begin(State(state.clone()), headers.clone())
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(state.standby_procs.ready_count().await, 0);
    #[cfg(target_os = "linux")]
    wait_pid_reaped(pid2).await;
    assert_eq!(
        crate::drain::abort(State(state.clone()), headers)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );

    state.standby_procs.schedule_replenish(spec.clone()).await;
    let pid3 = state
        .standby_procs
        .wait_ready(&spec.key, Duration::from_secs(5))
        .await
        .unwrap();
    state.shutdown().await;
    assert_eq!(state.standby_procs.ready_count().await, 0);
    #[cfg(target_os = "linux")]
    wait_pid_reaped(pid3).await;

    state.standby_procs.schedule_replenish(spec).await;
    assert_eq!(state.standby_procs.in_flight_count().await, 0);
    assert_eq!(state.standby_procs.ready_count().await, 0);

    let _ = std::fs::remove_file(&log_path);
}

#[tokio::test]
async fn evict_warm_for_harness_cancels_in_flight_replenishment() {
    let slow_init = r#"
import json, sys, time
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        time.sleep(0.25)
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
"#;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = acp_turn_req("evict-inflight-h", "s-inf", slow_init.to_owned());
    let spec = acp_spec_for(&req);

    state.standby_procs.schedule_replenish(spec.clone()).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    state.evict_warm_for_harness("evict-inflight-h").await;
    assert_eq!(state.standby_procs.in_flight_count().await, 0);
    assert_eq!(state.standby_procs.ready_count().await, 0);

    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state.standby_procs.ready_pid(&spec.key).await, None);
    assert_eq!(state.standby_procs.ready_count().await, 0);

    state.shutdown().await;
}

#[tokio::test]
async fn acp_dead_on_pop_and_ephemeral_broken_standby_fall_back_cleanly() {
    let good_script = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    m, i = msg.get("method"), msg.get("id")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"sessionId":"ok-eph"}}), flush=True)
    elif m == "session/prompt":
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"update":{"sessionUpdate":"agent_message_chunk","content":{"text":"fallback-ok"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{"stopReason":"end_turn"}}), flush=True)
    elif m in ("session/close", "session/delete"):
        print(json.dumps({"jsonrpc":"2.0","id":i,"result":{}}), flush=True)
"#;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut eph_req = acp_turn_req("eph-broken-h", "s-dead", good_script.to_owned());
    eph_req.ephemeral = true;
    eph_req.fresh = true;
    eph_req.mcp = None;
    eph_req.permission_mode = PermissionMode::Supervised;
    eph_req.harness.disable_default_tools = true;
    let good_spec = acp_spec_for(&eph_req);

    let mut dead_proc = acp_stdio::spawn_and_init_standby(&good_spec).await.unwrap();
    let _ = dead_proc.child.kill().await;
    state
        .standby_procs
        .insert_ready_for_test(&good_spec, StandbyProcess::Acp(dead_proc))
        .await;
    assert_eq!(run_complete_text(&state, eph_req.clone()).await, "fallback-ok");

    let exit_on_new = r#"
import json, sys
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("method") == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":msg["id"],"result":{}}), flush=True)
    elif msg.get("method") == "session/new":
        sys.exit(0)
"#;
    let mut broken_spec = good_spec.clone();
    broken_spec.args[2] = exit_on_new.to_owned();
    let broken_proc = acp_stdio::spawn_and_init_standby(&broken_spec).await.unwrap();
    state
        .standby_procs
        .insert_ready_for_test(&good_spec, StandbyProcess::Acp(broken_proc))
        .await;
    assert_eq!(run_complete_text(&state, eph_req).await, "fallback-ok");

    state.shutdown().await;
}
