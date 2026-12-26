use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::state::ProxyState;

const PROGRAM: &str = r#"
import os,json,sys,time
def send(**v):print(json.dumps(v),flush=True)
def update(kind,**v):
    send(jsonrpc="2.0",method="session/update",params={"sessionId":"s","update":{"sessionUpdate":kind,**v}})
for line in sys.stdin:
    v=json.loads(line)
    if "id" not in v:continue
    def reply(**result):send(jsonrpc="2.0",id=v["id"],result=result)
    if v["method"]=="session/prompt":
        update("agent_message_chunk",messageId="a",content={"type":"text","text":"start"})
        update("tool_call",toolCallId="1",title="inspect",status="pending")
        with open(os.path.join(sys.argv[1],"runs"),"a") as f:f.write("one\n")
        while not os.path.isfile(os.path.join(sys.argv[1],"continue")):time.sleep(0.01)
        update("tool_call_update",toolCallId="1",status="completed",rawOutput="result")
        update("agent_message_chunk",messageId="b",content={"type":"text","text":"end"})
        update("usage_update",used=12,size=500,cost={"currency":"USD","amount":0.1})
        for _ in range(3):update("future_tag",payload="must-not-be-projected")
        reply(stopReason="end_turn")
        break
    reply(protocolVersion=1,sessionId="s")
"#;

fn frames(s: &str) -> Vec<Value> {
    s.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(|data| serde_json::from_str(data.trim()).unwrap())
        .collect()
}

async fn exercise(dir: &Path, url: &str) {
    let http = reqwest::Client::new();
    let req = super::mock_acp_turn_req(
        "session",
        "agent",
        "python3",
        vec![
            "-u".into(),
            "-c".into(),
            PROGRAM.into(),
            dir.display().to_string(),
        ],
    );
    let mut body = serde_json::to_value(req).unwrap();
    body["operation_id"] = json!("one");
    body["replay_events"] = json!(true);
    let submit = || {
        http.post(format!("{url}/v1/turns/stream"))
            .header("Content-type", "application/json")
            .body(body.to_string())
            .send()
    };
    let running = submit().await.unwrap();
    assert_eq!(running.status(), 200);
    while !dir.join("runs").exists() {
        tokio::task::yield_now().await;
    }
    drop(running);
    let lookup = format!("{url}/v1/operations/one");
    let live = http.get(format!("{lookup}/stream")).send().await.unwrap();
    assert_eq!(live.status(), 200);
    std::fs::write(dir.join("continue"), "ok").unwrap();
    let first = frames(&live.text().await.unwrap());
    verify_frames(&first);
    verify_lookup(&http, lookup, &first).await;
    let duplicate = submit().await.unwrap();
    assert_eq!(frames(&duplicate.text().await.unwrap()), first);
    assert_eq!(std::fs::read_to_string(dir.join("runs")).unwrap(), "one\n");
}

#[tokio::test]
async fn disconnect_and_attach_between_tool_call_and_result_executes_once() {
    let dir = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    let mut state = ProxyState::try_new(None, 300, false).unwrap();
    state.operations = crate::operations::Operations::temporary(&dir).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let task = tokio::spawn(async move {
        axum::serve(listener, crate::router(state)).await.unwrap();
    });
    let result = tokio::time::timeout(Duration::from_secs(12), exercise(&dir, &url)).await;
    task.abort();
    let _ = task.await;
    std::fs::remove_dir_all(dir).unwrap();
    result.unwrap();
}

#[tokio::test]
async fn unclean_restart_restores_only_the_current_draft_and_never_reports_success() {
    use crate::operations::{Entry, Operations};
    let dir = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    let store = Operations::temporary(&dir).unwrap();
    let req = super::mock_acp_turn_req("sid", "agent", "python3", vec![]);
    let id = "interrupted".to_owned();
    let Entry::New(tx) = store.access(id.clone(), Some(&req)).await.unwrap() else {
        panic!("missing writer")
    };
    let frames = vec![
        json!({"type":"assistant_segment","text":"already sent","seq":2}),
        json!({"type":"delta","text":"discarded","seq":3}),
        json!({"type":"assistant_snapshot","text":"part","seq":4}),
        json!({"type":"delta","text":"ial","seq":5,"operation_id":id,"turn_id":1}),
    ];
    store.save(id.clone(), frames.clone()).await;
    drop(tx);
    drop(store);
    let store = Operations::temporary(&dir).unwrap();
    let Entry::Terminal(receipt, replay) = store.access(id, Some(&req)).await.unwrap() else {
        panic!("turn resubmitted")
    };
    assert_eq!(replay, frames);
    assert_eq!(receipt["answer"], "partial");
    assert_eq!(receipt["type"], "error");
    assert_eq!(receipt["stop_reason"], "interrupted");
    assert_eq!(receipt["operation_id"], "interrupted");
    assert_eq!(receipt["retryable"], true);
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}

fn verify_frames(first: &[Value]) {
    assert_eq!(first.last().unwrap()["answer"], "end");
    for kind in [
        "assistant_segment",
        "tool_call",
        "tool_result",
        "usage",
        "done",
    ] {
        assert_eq!(
            first.iter().filter(|v| v["type"] == kind).count(),
            1,
            "{first:?}"
        );
    }
    let unknown = first.iter().find(|v| v["kind"] == "unhandled").unwrap();
    assert_eq!(unknown["data"], json!({"name":"future_tag","count":3}));
    assert!(!format!("{first:?}").contains("must-not-be-projected"));
}

async fn verify_lookup(http: &reqwest::Client, lookup: String, first: &[Value]) {
    let stored = http.get(lookup).send().await.unwrap().text().await.unwrap();
    let meta: Value = serde_json::from_str(&stored).unwrap();
    assert_eq!(meta["phase"], "terminal");
    assert_eq!(meta["receipt"], *first.last().unwrap());
    assert_eq!(
        meta["frames"].as_array().unwrap(),
        &first[..first.len() - 1]
    );
}

#[tokio::test]
async fn context_only_replays_after_restart_without_starting_a_draft() {
    use crate::operations::{Entry, Operations};
    use tokio::sync::{mpsc, watch};
    let dir = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    let store = Operations::temporary(&dir).unwrap();
    let req = super::mock_acp_turn_req("sid", "agent", "python3", vec![]);
    let id = "context".to_owned();
    let Entry::New(stream) = store.access(id.clone(), Some(&req)).await.unwrap() else {
        panic!("missing writer")
    };
    let forwarder = crate::replay::Forwarder::new(Some((id.clone(), stream)), store, &req);
    let (tx, rx) = mpsc::unbounded_channel();
    let (out, mut live) = mpsc::unbounded_channel();
    crate::turn::context(&tx, 12, None);
    drop(tx);
    let draft = forwarder.run(rx, watch::channel(0).0, out).await;
    assert!(draft.finish(Err("lost".into())).is_err());
    let frame = live.try_recv().unwrap();
    assert_eq!(frame["event_kind"], "context_updated");
    assert_eq!(frame["operation_id"], id);
    assert_eq!(frame["seq"], 1);
    assert_eq!(frame["turn_id"], req.turn_id);
    let store = Operations::temporary(&dir).unwrap();
    let Entry::Terminal(receipt, replay) = store.access(id, Some(&req)).await.unwrap() else {
        panic!("turn resubmitted")
    };
    assert_eq!(replay, [frame]);
    assert!(receipt["stop_reason"].is_null());
    drop(store);
    std::fs::remove_dir_all(dir).unwrap();
}
