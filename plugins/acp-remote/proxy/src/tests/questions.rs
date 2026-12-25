use std::time::Duration;

use nacho_contracts::acp_remote::{AcpHarnessLaunchSpec, AcpProtocol};
use nacho_contracts::agent::ExternalSteerReq;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use super::sample_req;
use crate::state::ProxyState;

const HARNESS: &str = r#"
import json, sys
def send(**frame):
    print(json.dumps(frame), flush=True)
def notify(method, **data):
    send(method=method,params=dict(threadId="t",turnId="u",**data))
for line in sys.stdin:
    msg = json.loads(line)
    method, i = msg.get("method"), msg.get("id")
    if method == "initialize":
        send(id=i,result={})
    elif method == "thread/start":
        send(id=i,result={"thread":{"id":"t"}})
    elif method == "turn/start":
        send(id=i,result={"turn":{"id":"u"}})
        notify("item/agentMessage/delta",delta="Before")
        notify("item/completed",item={"type":"agentMessage","text":"Before"})
        question = dict(type="agentMessage",delivery="async",text="Ship?\n- Yes\n- No",
                        questions=[dict(title="Ship?",options=["Yes","No"])])
        notify("item/started",item=question)
        notify("item/completed",item=question)
    elif method == "turn/steer":
        assert msg["params"]["input"][0]["text"] == "Yes"
        send(id=i,result={})
        notify("item/started",item=dict(type="userMessage",clientId=msg["params"]["clientUserMessageId"]))
        notify("item/agentMessage/delta",delta="After")
        send(id="rpc",method="item/tool/requestUserInput",params=dict(threadId="t",turnId="u",
            questions=[dict(id="when",question="When?",options=None),
                       dict(id="where",question="Where?",isOther=True,options=[dict(label="Here",description="Local")])]))
    elif i == "rpc":
        assert msg["result"] == {"answers":{"when":{"answers":["Now"]},"where":{"answers":["Here"]}}}
        notify("item/completed",item={"type":"agentMessage","text":"Done"})
        notify("turn/completed",turn={"id":"u","status":"completed"})
        break
"#;

async fn next(rx: &mut mpsc::UnboundedReceiver<Value>, kind: &str) -> Value {
    loop {
        let event = rx.recv().await.expect("stream closed");
        if event["type"] == kind {
            return event;
        }
        assert!(matches!(
            event["type"].as_str(),
            Some("status" | "delta" | "input_delivery" | "activity")
        ));
    }
}

async fn respond(state: &ProxyState, mut rx: mpsc::UnboundedReceiver<Value>) {
    assert_eq!(next(&mut rx, "assistant_segment").await["text"], "Before");
    assert_eq!(
        next(&mut rx, "assistant_segment").await["text"],
        "Ship?\n- Yes\n- No"
    );
    let ask = next(&mut rx, "question").await;
    assert_eq!(ask["delivery"], "follow_up");
    assert_eq!(ask["steps"][0]["input"]["options"][1]["label"], "No");
    assert_eq!(
        next(&mut rx, "status").await["detail"],
        "Question ready to answer"
    );
    steer_answer(state, rx, ask).await;
}

async fn steer_answer(state: &ProxyState, mut rx: mpsc::UnboundedReceiver<Value>, ask: Value) {
    let req = ExternalSteerReq {
        session_id: "sess-1".into(),
        turn_id: 2,
        id: ask["id"].as_str().unwrap().into(),
        prompt: "Yes".into(),
        images: Vec::new(),
        answers: None,
    };
    assert!(state.steer(req.clone()).await);
    assert_eq!(next(&mut rx, "question_closed").await["id"], ask["id"]);
    assert_eq!(next(&mut rx, "assistant_segment").await["text"], "After");
    respond_blocking(state, rx, req).await;
}

async fn respond_blocking(
    state: &ProxyState,
    mut rx: mpsc::UnboundedReceiver<Value>,
    mut req: ExternalSteerReq,
) {
    let ask = next(&mut rx, "question").await;
    assert_eq!(ask["delivery"], "blocking");
    assert_eq!(
        next(&mut rx, "status").await["detail"],
        "Waiting for your answer..."
    );
    assert_eq!(ask["steps"][0]["input"]["type"], "text");
    assert_eq!(
        ask["steps"][1]["input"]["options"][0]["description"],
        "Local"
    );
    req.prompt.clear();
    req.answers = Some([("q0".into(), "Now".into()), ("q1".into(), "Here".into())].into());
    assert!(!state.steer(req.clone()).await);
    req.id = ask["id"].as_str().unwrap().into();
    confirm_delivery(state, rx, req, ask).await;
}

async fn confirm_delivery(
    state: &ProxyState,
    mut rx: mpsc::UnboundedReceiver<Value>,
    mut req: ExternalSteerReq,
    ask: Value,
) {
    req.turn_id = 3;
    assert!(!state.steer(req.clone()).await);
    req.turn_id = 2;
    assert!(state.steer(req.clone()).await);
    assert_eq!(next(&mut rx, "question_closed").await["id"], ask["id"]);
    assert!(!state.steer(req).await);
}

#[tokio::test]
async fn async_question_is_a_segment_and_rpc_input_is_not_an_approval() {
    let state = ProxyState::try_new(Some("token".into()), 300, false).unwrap();
    let launch = AcpHarnessLaunchSpec {
        base_args: vec!["-u".into(), "-c".into(), HARNESS.into()],
        ..Default::default()
    };
    let mut req = sample_req("python3", AcpProtocol::JsonRpcThreadStream, launch);
    req.mcp = None;
    let (cancel, cancel_rx) = oneshot::channel();
    let _guard = state.register_turn(&req, cancel).await;
    let (tx, rx) = mpsc::unbounded_channel();
    let run = crate::run_harness(&state, &req, &tx, cancel_rx);
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run, respond(&state, rx))
    })
    .await
    .unwrap();
    let reply = outcome.unwrap();
    assert!(reply.stop.is_none());
    assert_eq!(reply.answer, "Done");
    state.shutdown().await;
}
