use axum::Json;
use axum::body::to_bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpJsonlDialect, AcpProtocol, AcpProxyTurnReq,
};
use nacho_contracts::llm::CompleteRes;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use super::sample_req;
use crate::operations::Submission;
use crate::state::ProxyState;

fn request(protocol: AcpProtocol, script: &str) -> AcpProxyTurnReq {
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".into(), "-c".into(), script.into()],
        ephemeral_env: [("TEMPORARY".into(), "1".into())].into_iter().collect(),
        ephemeral_args: vec!["--temporary".into(), String::new()],
        ephemeral_thread_params: [("temporary".into(), json!(true))].into_iter().collect(),
        ..Default::default()
    };
    let mut req = sample_req("python3", protocol, launch);
    req.ephemeral = true;
    req.harness.disable_default_tools = false;
    req.fresh = false;
    req.external_session_id = Some("existing".into());
    req.system_prompt = None;
    req
}

async fn complete(state: &ProxyState, req: AcpProxyTurnReq) -> String {
    let response = crate::complete::handle(State(state.clone()), HeaderMap::new(), Json(req)).await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    assert_eq!(status, StatusCode::OK, "{bytes:?}");
    let res: CompleteRes = serde_json::from_slice(&bytes).unwrap();
    assert!(res.tool_calls.is_empty());
    assert_eq!(res.finish_reason, "stop");
    res.content
}

#[test]
fn legacy_turn_defaults_to_persistent_execution() {
    let mut body = json!(request(AcpProtocol::AcpStdio, ""));
    body.as_object_mut().unwrap().remove("ephemeral");
    body["harness"]["launch"] = json!({});
    let req: AcpProxyTurnReq = serde_json::from_value(body).unwrap();
    assert!(!req.ephemeral);
    assert!(req.harness.fast_models.is_empty());
    assert!(req.harness.launch.ephemeral_args.is_empty());
    assert!(req.harness.launch.ephemeral_thread_params.is_empty());
}

#[tokio::test]
async fn ephemeral_submission_skips_journal_and_persistent_cli() {
    let mut req = request(
        AcpProtocol::CliJsonStream,
        r#"
import json, os, sys
assert sys.argv[1:] == ["--temporary", "", "--locked", "inspect tests"]
assert os.environ["NACHO_DISABLE_DEFAULT_TOOLS"] == "1"
assert not os.getenv("NACHO_MCP_TOKEN")
assert os.getenv("TEMPORARY") == "1"
print(json.dumps({"type":"result","result":"answer","session_id":"ignored"}))
import time
time.sleep(30)
"#,
    );
    req.harness.launch.persistent_stdin_turns = true;
    req.harness.launch.disable_tools_args = vec!["--locked".into()];
    req.harness.launch.jsonl_dialect = AcpJsonlDialect::AssistantContentStream;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let submission = Submission {
        operation_id: Some("invalid/id".into()),
        request: req,
    };
    let res =
        crate::run_turn_stream(State(state.clone()), HeaderMap::new(), Json(submission)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = to_bytes(res.into_body(), 4096).await.unwrap();
    let answer: CompleteRes = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(answer.content, "answer");
    assert_eq!(state.active_count().await, 0);
}

#[tokio::test]
async fn ephemeral_rpc_preserves_an_existing_warm_process_and_thread() {
    let mut req = request(
        AcpProtocol::JsonRpcThreadStream,
        r#"
import json, sys
temporary = sys.argv[1:] == ["--temporary", ""]
for line in sys.stdin:
    msg = json.loads(line)
    method = msg["method"]
    if method == "initialize":
        print(json.dumps({"id":msg["id"],"result":{}}))
    elif method == "thread/start":
        assert msg["params"].get("temporary", False) == temporary
        print(json.dumps({"id":msg["id"],"result":{"thread":{"id":str(temporary)}}}))
    elif method == "turn/start":
        print(json.dumps({"method":"item/agentMessage/delta","params":{"delta":str(temporary)}}))
        print(json.dumps({"method":"turn/completed"}))
    else:
        assert method == "notifications/initialized"
"#,
    );
    req.mcp = None;
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut normal = req.clone();
    normal.ephemeral = false;
    normal.fresh = true;
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_cancel, rx) = oneshot::channel();
    assert_eq!(
        crate::run_harness(&state, &normal, &tx, rx).await.unwrap(),
        "False"
    );
    let warm = state.take_warm_rpc(&req.session_id).await.unwrap();
    let pid = warm.child.id();
    state.put_warm_rpc(&req.session_id, warm).await;
    assert_eq!(complete(&state, req).await, "True");
    let warm = state.take_warm_rpc(&normal.session_id).await.unwrap();
    assert_eq!(warm.child.id(), pid);
    assert_eq!(
        state.external_id(&normal.session_id).await.as_deref(),
        Some("False")
    );
}

#[tokio::test]
async fn ephemeral_stdio_uses_no_servers_and_refuses_permission_requests() {
    let req = request(
        AcpProtocol::AcpStdio,
        r#"
import json, sys
assert sys.argv[1:] == ["--temporary", ""]
for line in sys.stdin:
    msg = json.loads(line)
    method = msg["method"]
    result = {}
    if method == "session/new":
        assert msg["params"]["mcpServers"] == []
        result = {"sessionId":"temporary"}
    elif method == "session/prompt":
        print(json.dumps({"method":"session/request_permission","id":90,"params":{
            "toolCall":{"kind":"read"},"options":[{"kind":"allow_once","optionId":"yes"}]}}))
        assert json.loads(sys.stdin.readline())["result"]["outcome"]["outcome"] == "cancelled"
        for kind in ["agent_thought_chunk","agent_message_chunk"]:
            print(json.dumps({"method":"session/update","params":{"update":{
                "sessionUpdate":kind,"content":{"text":kind}}}}))
    elif method == "session/delete":
        assert msg["params"]["sessionId"] == "temporary"
    else:
        assert method == "initialize"
    print(json.dumps({"id":msg["id"],"result":result}))
"#,
    );
    let state = ProxyState::try_new(None, 300, false).unwrap();
    assert_eq!(complete(&state, req).await, "agent_message_chunk");
    assert_eq!(state.active_count().await, 0);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn dropping_a_completion_terminates_the_child() {
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    let state = ProxyState::try_new(None, 300, false).unwrap();
    let marker = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    let script = format!(
        "import os,time\nwith open({marker:?}, 'w') as f: f.write(str(os.getpid()))\ntime.sleep(30)"
    );
    let req = request(AcpProtocol::CliJsonStream, &script);
    let task_state = state.clone();
    let task = tokio::spawn(async move { crate::complete::respond(&task_state, req).await });
    timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(pid) = std::fs::read_to_string(&marker)
                && let Ok(pid) = pid.parse::<u32>()
            {
                task.abort();
                let _ = task.await;
                while std::path::Path::new(&format!("/proc/{pid}")).exists() {
                    sleep(Duration::from_millis(10)).await;
                }
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    std::fs::remove_file(marker).unwrap();
    assert_eq!(state.active_count().await, 0);
}
