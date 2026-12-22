use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpMcpBinding, AcpMcpDelivery, AcpProtocol, AcpProxyTurnReq,
};

use super::sample_req;
use crate::acp_stdio;
use crate::standby_pool::StandbyLaunchSpec;
use crate::state::ProxyState;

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

fn acp_spec_for(req: &AcpProxyTurnReq) -> StandbyLaunchSpec {
    let args = acp_stdio::full_args(&req.harness);
    let match_key = acp_stdio::acp_match_key(req, &args);
    acp_stdio::build_acp_standby_spec(req, &args, &match_key, Duration::from_secs(10)).unwrap()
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
