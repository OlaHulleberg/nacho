use std::time::Duration;

use nacho_contracts::acp_remote::{AcpProtocol, AcpSteering};
use nacho_contracts::agent::ExternalSteerReq;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

use super::sample_req;
use crate::state::ProxyState;

const SERVER: &str = r#"
import json, sys
def send(**frame):
    print(json.dumps(frame), flush=True)
def text(s):
    update = dict(sessionUpdate="agent_message_chunk", content=dict(type="text",text=s))
    send(method="session/update",params=dict(sessionId="s",update=update))
def read(method):
    msg = json.loads(next(sys.stdin))
    assert msg["method"] == method, msg["method"]
    return msg
def followup(s):
    msg = read("session/prompt")
    assert msg["params"] == dict(sessionId="s",prompt=[dict(type="text",text=s)])
    return msg["id"]
def finish(i, **fields):
    send(id=i, result=dict(stopReason="end_turn",**fields))
send(id=read("initialize")["id"],result=init)
send(id=read("session/new")["id"],result=dict(sessionId="s"))
original = read("session/prompt")["id"]
text("Before")
"#;

async fn exercise(
    mode: AcpSteering,
    advertised: bool,
    script: &str,
    inputs: &[&str],
) -> Vec<String> {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let init = json!({"protocolVersion":1,"_meta":{"steering":{"supported":advertised}}});
    let script = format!("import json\ninit=json.loads('{init}')\n{SERVER}\n{script}");
    let mut req = sample_req("python3", AcpProtocol::AcpStdio, Default::default());
    req.harness.args = vec!["-u".into(), "-c".into(), script];
    req.harness.launch.acp_steering = mode;
    req.mcp = None;
    let (cancel, stop) = oneshot::channel();
    let _turn = state.register_turn(&req, cancel).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    for id in inputs {
        assert!(
            state
                .steer(ExternalSteerReq {
                    session_id: req.session_id.clone(),
                    turn_id: req.turn_id,
                    id: (*id).into(),
                    prompt: (*id).into(),
                    answers: None,
                    images: vec![],
                })
                .await
        );
    }
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        crate::run_harness(&state, &req, &tx, stop),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(reply.stop.is_none(), "{reply:?}");
    let mut events = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        match frame["type"].as_str() {
            Some("delta") => events.push(frame["text"].as_str().unwrap().to_owned()),
            Some("input_delivery") => {
                assert_eq!(frame["turn_id"], req.turn_id);
                events.push(format!(
                    "{}:{}",
                    frame["id"].as_str().unwrap(),
                    frame["delivered"]
                ));
            }
            _ => {}
        }
    }
    events.push(reply.answer);
    events
}

#[tokio::test]
async fn hands_off_each_live_prompt_before_the_next_delta() {
    let script = r#"
second = followup("one")
assert second != original
finish(original)
text("Middle")
third = followup("two")
assert third not in (original, second)
finish(second)
text("After")
finish(third, usage=dict(inputTokens=20,outputTokens=5))
"#;
    let events = exercise(
        AcpSteering::SupersedingPrompt,
        false,
        script,
        &["one", "two"],
    )
    .await;
    assert_eq!(
        events,
        [
            "Before",
            "one:true",
            "Middle",
            "two:true",
            "After",
            "BeforeMiddleAfter"
        ]
    );
}

#[tokio::test]
async fn reordered_replies_do_not_lose_the_new_prompt_result() {
    let script = r#"
second = followup("one")
finish(second, usage=dict(inputTokens=20,outputTokens=5))
text("After")
finish(original)
"#;
    let events = exercise(AcpSteering::SupersedingPrompt, false, script, &["one"]).await;
    assert_eq!(events, ["Before", "After", "one:true", "BeforeAfter"]);
}

#[tokio::test]
async fn refused_followup_does_not_terminate_the_active_prompt() {
    let script = r#"
send(id=followup("one"), error=dict(code=-32603,message="Waiting for permission"))
text("After")
finish(original)
"#;
    let events = exercise(AcpSteering::SupersedingPrompt, false, script, &["one"]).await;
    assert_eq!(events, ["Before", "one:false", "After", "BeforeAfter"]);
}

#[tokio::test]
async fn handoff_with_usage_confirms_on_progress_and_continues() {
    let script = r#"
second = followup("one")
finish(original, usage=dict(inputTokens=20,outputTokens=5))
text("After")
finish(second, usage=dict(inputTokens=30,outputTokens=10))
"#;
    let events = exercise(AcpSteering::SupersedingPrompt, false, script, &["one"]).await;
    assert_eq!(events, ["Before", "one:true", "After", "BeforeAfter"]);
}

#[tokio::test]
async fn handoff_with_usage_confirms_on_direct_second_reply() {
    let script = r#"
second = followup("one")
finish(original, usage=dict(inputTokens=20,outputTokens=5))
finish(second, usage=dict(inputTokens=30,outputTokens=10))
"#;
    let events = exercise(AcpSteering::SupersedingPrompt, false, script, &["one"]).await;
    assert_eq!(events, ["Before", "one:true", "Before"]);
}

#[tokio::test]
async fn handoff_with_usage_followed_by_error_declines_and_keeps_original() {
    let script = r#"
second = followup("one")
finish(original, usage=dict(inputTokens=20,outputTokens=5))
send(id=second, error=dict(code=-32603,message="Busy"))
"#;
    let events = exercise(AcpSteering::SupersedingPrompt, false, script, &["one"]).await;
    assert_eq!(events, ["Before", "one:false", "Before"]);
}

#[tokio::test]
async fn reordered_replies_with_usage_on_original_still_confirm_handoff() {
    let script = r#"
second = followup("one")
finish(second, usage=dict(inputTokens=30,outputTokens=10))
text("After")
finish(original, usage=dict(inputTokens=20,outputTokens=5))
"#;
    let events = exercise(AcpSteering::SupersedingPrompt, false, script, &["one"]).await;
    assert_eq!(events, ["Before", "After", "one:true", "BeforeAfter"]);
}

#[tokio::test]
async fn final_usage_racing_a_steer_is_not_a_delivery_receipt() {
    let script = r#"
followup("one")
finish(original, usage=dict(inputTokens=20,outputTokens=5))
"#;
    let events = exercise(AcpSteering::SupersedingPrompt, false, script, &["one"]).await;
    assert_eq!(events, ["Before", "Before"]);
}

#[tokio::test]
async fn plain_acp_still_requires_the_steering_extension() {
    let script = r#"
msg = read("_session/steering")
assert msg["params"]["_meta"]["steering"]["idleBehavior"] == "promptRequired"
send(id=msg["id"], result=dict(outcome="injected"))
finish(original)
"#;
    let events = exercise(AcpSteering::Advertised, true, script, &["one"]).await;
    assert_eq!(events, ["Before", "one:true", "Before"]);
    let events = exercise(AcpSteering::Advertised, false, "finish(original)", &["one"]).await;
    assert_eq!(events, ["one:false", "Before", "Before"]);
}
