use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use nacho_contracts::acp_remote::{
    AcpHarnessLaunchSpec, AcpJsonlDialect, AcpProtocol, AcpProxyTurnReq,
};
use nacho_contracts::agent::ExternalSteerReq;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{sample_image, sample_req};
use crate::state::ProxyState;

const PRELUDE: &str = r#"#!/usr/bin/env python3
import sys, json, uuid
def get(method):
    m = json.loads(sys.stdin.readline())
    assert m.get('method') == method, m
    return m
def send(**msg):
    print(json.dumps(msg), flush=True)
def reply(method, **result):
    msg = get(method)
    send(id=msg['id'],result=result)
    return msg['params']
def notify(method, **params):
    send(method=method,params=params)
"#;

fn harness(protocol: AcpProtocol, script: &str) -> AcpProxyTurnReq {
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".into(), "-c".into(), format!("{PRELUDE}{script}")],
        ..Default::default()
    };
    let mut req = sample_req("python3", protocol, launch);
    req.mcp = None;
    req
}

async fn exercise(req: AcpProxyTurnReq, delivered: Option<bool>) -> Vec<Value> {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let (cancel, rx) = oneshot::channel();
    let _reader = state.register_turn(&req, cancel).await;
    let (tx, mut frames) = mpsc::unbounded_channel();
    let input = ExternalSteerReq {
        session_id: req.session_id.clone(),
        turn_id: req.turn_id,
        id: "pending".into(),
        prompt: "redirect".into(),
        images: vec![sample_image()],
    };
    let submit = async {
        assert!(state.steer(input.clone()).await);
        let stale = ExternalSteerReq {
            turn_id: req.turn_id + 1,
            ..input
        };
        assert!(!state.steer(stale).await);
    };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(8), async {
        tokio::join!(crate::run_harness(&state, &req, &tx, rx), submit)
    })
    .await
    .unwrap();
    assert_eq!(outcome.unwrap(), "answer");
    assert!(
        !state
            .cancel_session(&req.session_id, Some(req.turn_id + 1))
            .await
    );
    drop(tx);
    let mut events = Vec::new();
    while let Some(frame) = frames.recv().await {
        events.push(frame);
    }
    let receipts: Vec<_> = events
        .iter()
        .filter(|v| v["type"] == "input_delivery")
        .cloned()
        .collect();
    let expected: Vec<Value> = delivered
        .into_iter()
        .map(|ok| {
            json!({
                "type":"input_delivery","id":"pending","turn_id":req.turn_id,"delivered":ok
            })
        })
        .collect();
    assert_eq!(receipts, expected);
    events
}

#[tokio::test]
async fn steering_requires_auth_and_retries_do_not_inject_twice() {
    use axum::Json;
    use axum::extract::{Path, State};
    use axum::http::{HeaderMap, StatusCode};

    let state = ProxyState::try_new(Some("token".into()), 300, false).unwrap();
    let req = harness(AcpProtocol::AcpStdio, "");
    let (cancel, _rx) = oneshot::channel();
    let _reader = state.register_turn(&req, cancel).await;
    let input = ExternalSteerReq {
        session_id: req.session_id.clone(),
        turn_id: req.turn_id,
        id: "m".into(),
        prompt: "nudge".into(),
        images: vec![],
    };
    let submit = |headers| {
        crate::steering::submit(
            State(state.clone()),
            headers,
            Path(req.session_id.clone()),
            Json(input.clone()),
        )
    };
    let mut inbox = state.take_inbox(&req).await.unwrap();
    assert_eq!(
        submit(HeaderMap::new()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(inbox.try_recv().is_err());
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer token".parse().unwrap());
    for _ in 0..2 {
        assert_eq!(submit(headers.clone()).await.status(), StatusCode::OK);
    }
    assert_eq!(inbox.try_recv().unwrap().prompt, "nudge");
    assert!(inbox.try_recv().is_err());
    assert!(
        state
            .cancel_session(&req.session_id, Some(req.turn_id))
            .await
    );
    assert!(!state.steer(input).await);
}

const CODEX: &str = r#"
reply("initialize")
get("notifications/initialized")
reply("thread/start",thread={"id":"thread"})
reply("turn/start",turn={"id":"active"})
p = reply("turn/steer",turnId="active")
assert p["threadId"] == "thread" and p["expectedTurnId"] == "active"
assert p["input"][0]["type"] == "image" and p["input"][1]["text"] == "redirect"
item = {"type":"userMessage","clientId":p["clientUserMessageId"]}
notify("turn/completed",threadId="thread",turn={"id":"other"})
notify("item/started",threadId="thread",turnId="other",item=item)
"#;
const END: &str = r#"
notify("item/agentMessage/delta",delta="answer")
notify("turn/completed",threadId="thread",turn={"id":"active"})
"#;

#[tokio::test]
async fn codex_steer_reply_and_foreign_items_are_not_delivery() {
    exercise(
        harness(AcpProtocol::JsonRpcThreadStream, &format!("{CODEX}{END}")),
        None,
    )
    .await;
}

#[tokio::test]
async fn codex_delivers_only_once_on_correlated_item() {
    let echo = r#"
for event in ["item/started","item/completed"]:
    notify(event,threadId="thread",turnId="active",item=item)
"#;
    exercise(
        harness(
            AcpProtocol::JsonRpcThreadStream,
            &format!("{CODEX}{echo}{END}"),
        ),
        Some(true),
    )
    .await;
}

fn claude(script: &str) -> AcpProxyTurnReq {
    let mut req = harness(AcpProtocol::CliJsonStream, script);
    req.harness.launch.persistent_stdin_turns = true;
    req.harness.launch.persistent_stdin_args = vec!["--replay-user-messages".into()];
    req.harness.launch.jsonl_dialect = AcpJsonlDialect::AssistantContentStream;
    req
}

#[tokio::test]
async fn claude_waits_past_replay_and_original_result_for_steered_reply() {
    let req = claude(
        r#"
initial = get(None)
m = get(None)
assert m["priority"] == "next" and uuid.UUID(m["uuid"]).version == 4
assert "redirect" in str(m["message"]["content"])
send(type="user",isReplay=True,uuid=m["uuid"])
send(type="result",result="original",user_message_uuid="different")
send(type="command_lifecycle",state="started",command_uuid=m["uuid"])
send(type="result",result="answer",user_message_uuids=[m["uuid"]])
"#,
    );
    exercise(req, Some(true)).await;
}

#[tokio::test]
async fn claude_late_result_echo_preserves_the_new_text_and_message_usage() {
    let req = claude(
        r#"
get(None)
m = get(None)
send(type="result",result="original",user_message_uuid="different")
send(type="stream_event",event={"type":"message_start","message":{"usage":{"input_tokens":42}}})
send(type="stream_event",event={"type":"content_block_delta","delta":{"type":"text_delta","text":"answer"}})
send(type="assistant",message={"content":[{"type":"text","text":"answer"}]})
send(type="result",result="",user_message_uuids=[m["uuid"]],usage={"input_tokens":900})
"#,
    );
    let events = exercise(req, Some(true)).await;
    let usage = events
        .iter()
        .find(|frame| frame["type"] == "usage")
        .unwrap();
    assert_eq!(usage["context_used"], 42);
    assert_eq!(
        events
            .iter()
            .filter(|frame| frame["type"] == "delta")
            .count(),
        1
    );
}

#[tokio::test]
async fn claude_refusal_preserves_the_original_answer() {
    let req = claude(
        r#"
get(None)
m = get(None)
send(type="result",result="answer",user_message_uuid="different")
send(type="command_lifecycle",state="refused",command_uuid=m["uuid"])
"#,
    );
    exercise(req, Some(false)).await;
}

#[tokio::test]
async fn acp_extension_injects_or_explicitly_requests_a_later_prompt() {
    let script = r#"
reply("initialize",_meta={"steering":{"supported":True}})
reply("session/new",sessionId="native")
first = get("session/prompt")
p = reply("_session/steering",outcome="OUTCOME")
assert p["sessionId"] == "native" and p["prompt"][-1]["text"] == "redirect"
assert p["_meta"]["steering"]["idleBehavior"] == "promptRequired"
notify("session/update",update={"sessionUpdate":"agent_message_chunk","content":{"text":"answer"}})
send(id=first["id"],result={"stopReason":"end_turn"})
"#;
    for (outcome, delivered) in [("injected", true), ("promptRequired", false)] {
        exercise(
            harness(AcpProtocol::AcpStdio, &script.replace("OUTCOME", outcome)),
            Some(delivered),
        )
        .await;
    }
}

#[tokio::test]
async fn unsupported_acp_returns_startup_input_without_a_second_prompt() {
    let script = r#"
reply("initialize")
reply("session/new",sessionId="native")
first = get("session/prompt")
notify("session/update",update={"sessionUpdate":"agent_message_chunk","content":{"text":"answer"}})
send(id=first["id"],result={"stopReason":"end_turn"})
"#;
    exercise(harness(AcpProtocol::AcpStdio, script), Some(false)).await;
}

#[tokio::test]
async fn session_server_waits_for_model_delivery_and_streams_answer() {
    let script = r#"
assert reply("initialize",protocolVersion=1)["capabilities"]["turnSteered"]
get("initialized")
config = reply("session/start",state={"session":{"id":"native"}})["agentConfig"]
assert config["enabledTools"] == ["nacho_*","mcp_nacho.*"]
assert "nmcp_secret" not in str(config)
reply("turn/start",turn={"id":"active"})
p = reply("turn/steer",accepted=True)
assert p["sessionId"] == "native" and p["expectedTurnId"] == "active"
assert p["message"][0]["attachment"]["mimeType"] == "image/png"
notify("turn/steered",sessionId="native",turnId="active",deliveryId=p["deliveryId"])
notify("history/entryAdded",sessionId="native",entry={"turnId":"active","id":"e","role":"assistant","content":[]})
notify("history/entryUpdated",sessionId="native",entryId="e",patch=[{"op":"append","path":"/content/0/text","value":"answer"}])
notify("turn/completed",sessionId="native",turn={"id":"active","status":"completed"})
"#;
    session_server(script, None, true).await;
}

#[tokio::test]
async fn session_server_replies_during_resume_and_steer_and_requeues_declined_input() {
    let script = r#"
reply("initialize",protocolVersion=1)
get("initialized")
resume = get("session/resume")
assert resume["params"]["sessionId"] == "pruned"
send(method="session/request_permission",id=resume["id"],params={
    "toolCall":{"kind":"execute"},
    "options":[{"kind":"allow_once","optionId":"yes"},{"kind":"reject_once","optionId":"no"}]
})
permission = get(None)
assert permission["id"] == resume["id"]
assert permission["result"]["outcome"]["optionId"] == "no"
send(id=resume["id"],error={"code":"not_found","data":{"harnessCode":"session_not_found"}})
fresh = reply("session/start",state={"session":{"id":"new"}})
assert fresh["agentConfig"] == resume["params"]["agentConfig"]
assert reply("turn/start",turn={"id":"active"})["sessionId"] == "new"
steer = get("turn/steer")
assert steer["params"]["sessionId"] == "new"
send(method="callback/call",id=steer["id"],params={"callback":{"callbackId":"approval"}})
ack = get(None)
assert ack["id"] == steer["id"]
assert ack["result"] == {"callbackId":"approval","accepted":False}
send(method="unknown",id="request",params={})
unsupported = get(None)
assert unsupported["id"] == "request" and "error" in unsupported
send(id=steer["id"],result={"accepted":False})
notify("history/entryAdded",sessionId="new",entry={"turnId":"active","id":"e","role":"assistant","content":[{"type":"text","text":"answer"}]})
notify("turn/completed",sessionId="new",turn={"id":"active","status":"completed"})
"#;
    session_server(script, Some("pruned"), false).await;
}

async fn session_server(script: &str, resume: Option<&str>, delivered: bool) {
    let path = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    std::fs::write(&path, format!("{PRELUDE}{script}")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let launch = AcpHarnessLaunchSpec {
        session_server_command: Some(path.to_string_lossy().to_string()),
        ..Default::default()
    };
    let mut req = sample_req("unused", AcpProtocol::AcpStdio, launch);
    req.permission_mode = nacho_contracts::llm::PermissionMode::Supervised;
    req.fresh = resume.is_none();
    req.external_session_id = resume.map(str::to_owned);
    exercise(req, Some(delivered)).await;
    std::fs::remove_file(path).unwrap();
}
