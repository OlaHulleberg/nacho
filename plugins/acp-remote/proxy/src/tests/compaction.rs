use std::time::Duration;

use nacho_contracts::acp_remote::{AcpHarnessLaunchSpec, AcpJsonlDialect, AcpProtocol};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::sample_req;
use crate::state::ProxyState;

async fn run(protocol: AcpProtocol, script: &str) -> (crate::turn::Outcome, Vec<Value>) {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".into(), "-c".into(), script.into()],
        persistent_stdin_turns: protocol == AcpProtocol::CliJsonStream,
        jsonl_dialect: AcpJsonlDialect::AssistantContentStream,
        ..Default::default()
    };
    let mut req = sample_req("python3", protocol, launch);
    req.mcp = None;
    let (cancel, cancel_rx) = oneshot::channel();
    let _guard = state.register_turn(&req, cancel).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = tokio::time::timeout(
        Duration::from_secs(10),
        crate::run_harness(&state, &req, &tx, cancel_rx),
    )
    .await
    .unwrap();
    (result, std::iter::from_fn(|| rx.try_recv().ok()).collect())
}

fn successful(result: crate::turn::Outcome) -> String {
    let reply = result.unwrap();
    assert!(reply.stop.is_none(), "{reply:?}");
    reply.answer
}

fn check_boundary(frames: &[Value]) {
    let transcript: Vec<_> = frames
        .iter()
        .filter(|f| f["type"] != "status" && f["kind"] != "retry")
        .map(|f| (f["type"].as_str().unwrap(), f["text"].as_str()))
        .collect();
    assert_eq!(
        transcript,
        [
            ("delta", Some("Before")),
            ("assistant_segment", Some("Before")),
            ("compacted", None),
            ("delta", Some("After")),
        ]
    );
    assert!(
        frames
            .iter()
            .any(|f| f["detail"] == "Compacting context...")
    );
    assert!(!format!("{frames:?}").contains("private"));
}

const RPC: &str = r#"
import json, sys
def notify(method, **params):
    print(json.dumps(dict(method=method,params=dict(threadId="t",turnId="u",**params))))
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    result = {"thread":{"id":"t"},"turn":{"id":"u"}}
    print(json.dumps(dict(id=msg["id"],result=result)))
    if msg["method"] == "turn/start":
        break
notify("item/agentMessage/delta",delta="Before")
item = dict(type="contextCompaction",id="c")
notify("item/started",item=item)
print(json.dumps(dict(method="item/completed",params=dict(threadId="other",turnId="u",item=dict(type="contextCompaction",id="foreign")))))
notify("item/completed",item=item)
notify("item/completed",item=item)
notify("thread/compacted")
"#;

#[tokio::test]
async fn rpc_continues_after_compaction_and_retry() {
    let script = format!(
        r#"{RPC}
notify("error",willRetry=True,error=dict(message="retrying"))
notify("item/completed",item=dict(type="agentMessage",text="After"))
notify("turn/completed",turn=dict(id="u",status="completed"))
"#
    );
    let (result, frames) = run(AcpProtocol::JsonRpcThreadStream, &script).await;
    assert_eq!(successful(result), "After");
    check_boundary(&frames);
}

#[tokio::test]
async fn rpc_partial_output_does_not_mask_failure_or_interruption() {
    for status in ["failed", "interrupted"] {
        let script = format!(
            r#"{RPC}
notify("turn/completed",turn=dict(id="u",status="{status}"))
"#
        );
        let (result, _) = run(AcpProtocol::JsonRpcThreadStream, &script).await;
        let stop = result.unwrap().stop.unwrap();
        assert_eq!(
            stop.reason,
            if status == "interrupted" {
                "cancelled"
            } else {
                "failed"
            }
        );
    }
}

const CLI: &str = r#"
import json, sys
sys.stdin.readline()
def send(**data):
    print(json.dumps(data))
def text(value):
    send(type="assistant",message=dict(content=[dict(type="text",text=value)]))
text("Before")
send(type="system",subtype="status",status="compacting")
send(type="system",subtype="compact_boundary",uuid="c",compact_metadata=dict(trigger="auto"))
send(type="system",subtype="status",status=None,compact_result="success")
"#;

#[tokio::test]
async fn cli_boundary_is_not_a_result() {
    let script = format!(
        r#"{CLI}
text("After")
send(type="result",subtype="success",result="After")
"#
    );
    let (result, frames) = run(AcpProtocol::CliJsonStream, &script).await;
    assert_eq!(successful(result), "After");
    check_boundary(&frames);
}

#[tokio::test]
async fn cli_requires_successful_result_after_streamed_segments() {
    let (result, _) = run(AcpProtocol::CliJsonStream, CLI).await;
    let stop = result.unwrap().stop.unwrap();
    assert_eq!(stop.reason, "failed");
    assert!(stop.message.contains("exited before"), "{stop:?}");
    let script = format!(
        r#"{CLI}
send(type="result",subtype="error_during_execution",is_error=True,errors=["limit reached"])
"#
    );
    let (result, _) = run(AcpProtocol::CliJsonStream, &script).await;
    assert_eq!(result.unwrap().stop.unwrap().message, "limit reached");
}

#[tokio::test]
async fn acp_negotiates_updates_and_ignores_summary_and_duplicate_patches() {
    let script = r#"
import json, sys
def update(kind, **fields):
    print(json.dumps(dict(method="session/update",params=dict(sessionId="s",
        update=dict(sessionUpdate=kind,**fields)))))
for line in sys.stdin:
    msg = json.loads(line)
    if msg["method"] == "initialize":
        assert msg["params"]["clientCapabilities"]["session"]["compaction"] == {}
    if msg["method"] == "session/prompt":
        update("agent_message_chunk",content=dict(text="Before"))
        update("compaction_summary_chunk",compactionId="a",content=dict(text="private"))
        for i in range(2):
            update("compaction_update",compactionId="a",status="completed",summary=[])
        update("agent_message_chunk",content=dict(text="After"))
    print(json.dumps(dict(id=msg["id"],result=dict(sessionId="s",stopReason="end_turn"))))
"#;
    let (result, frames) = run(AcpProtocol::AcpStdio, script).await;
    assert_eq!(successful(result), "After");
    check_boundary(&frames);
}

#[tokio::test]
async fn cli_failure_is_not_a_success_marker_or_a_turn_failure() {
    let script = r#"
import json, sys
sys.stdin.readline()
def send(**data):
    print(json.dumps(data))
send(type="system",subtype="compact_boundary",parent_tool_use_id="child")
send(type="system",subtype="status",status="compacting")
send(type="system",subtype="status",status=None,compact_result="failed",compact_error="private")
send(type="result",subtype="success",result="Still running")
"#;
    let (result, frames) = run(AcpProtocol::CliJsonStream, script).await;
    assert_eq!(successful(result), "Still running");
    assert!(frames.iter().any(|v| v["type"] == "compaction_failed"));
    assert!(frames.iter().all(|v| v["type"] != "compacted"));
    assert!(!format!("{frames:?}").contains("private"));
}
