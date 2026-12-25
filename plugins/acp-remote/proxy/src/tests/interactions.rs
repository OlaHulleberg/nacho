use std::time::Duration;

use axum::routing::post;
use axum::{Json, Router};
use nacho_contracts::acp_remote::AcpMcpBinding;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::decisions::Decisions;
use crate::state::ProxyState;

const PEER: &str = r#"#!/usr/bin/env python3
import sys,json
def send(**v): print(json.dumps(v),flush=True)
def receive(): return json.loads(next(sys.stdin))
def event(method,**params):send(jsonrpc='2.0',method=method,params=params)
def ask(method,**params):
    send(jsonrpc='2.0',id=401,method=method,params=params)
    a=receive()
    assert a['id']==401
    return a
for line in sys.stdin:
    m=json.loads(line)
    if m.get('type')=='user':
        send(type='control_request',request_id='use',request={'subtype':'can_use_tool','tool_name':'Write','input':{'file':'x'},'permission_suggestions':[{'type':'setMode','mode':'acceptEdits','destination':'session'}]})
        a=receive()['response']
        assert a['request_id']=='use' and a['response']['behavior']=='allow' and a['response']['updatedPermissions'][0]['destination']=='session'
        send(type='result',subtype='success',result='claude')
        break
    if 'id' not in m:continue
    meth=m['method']
    def reply(**r):send(jsonrpc='2.0',id=m['id'],result=r)
    if meth=='session/prompt':
        opts=[{'kind':'allow_once','optionId':'only'},{'kind':'allow_always','optionId':'remember'}]
        tool={'title':'Edit file','toolCallId':'c','kind':'edit'}
        assert ask('session/request_permission',sessionId='foreign',toolCall=tool,options=opts)['error']['code']==-32602
        assert ask('session/request_permission',sessionId='s',toolCall=tool,options=opts)['result']['outcome']['optionId']=='remember'
        a=ask('elicitation/create',sessionId='s',mode='form',message='number',requestedSchema={'type':'object','properties':{'answer':{'type':'integer'}},'required':['answer']})
        assert a['result']['content']['answer']==42
        event('session/update',sessionId='s',update={'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'acp'}})
        reply(stopReason='end_turn')
        break
    if meth=='turn/start' and 'threadId' in m['params']:
        reply(turn={'id':'t'})
        q=[{'id':'answer','question':'How many?','options':None}]
        assert ask('item/tool/requestUserInput',threadId='s',turnId='other',questions=q)['error']['code']==-32602
        a=ask('item/tool/requestUserInput',threadId='s',turnId='t',questions=q)
        assert a['result']['answers']['answer']['answers']==['42']
        event('item/agentMessage/delta',threadId='s',turnId='t',itemId='i',delta='codex')
        event('turn/completed',threadId='s',turn={'id':'t','status':'completed'})
        break
    if meth=='turn/start':
        cb={'sessionId':'s','turnId':'t','id':'e','callbackId':'cb','title':'Proceed?','state':{'status':'open'},'detail':{'kind':'approval','choices':['approve','deny','approve_permanently'],'effect':{'kind':'write'}}}
        a=ask('callback/call',callback=cb)
        assert a['result']=={'accepted':True,'callbackId':'cb'}
        reply(turn={'id':'t'})
        answer=receive()
        assert answer['method']=='callback/result'
        assert answer['params']['result']=={'callbackId':'cb','output':{'type':'approval','decision':{'type':'approve_permanently'}}}
        send(jsonrpc='2.0',id=answer['id'],result={'accepted':True})
        event('turn/completed',sessionId='s',eventId=1,turn={'id':'t','status':'completed','finalAnswer':'vibe'})
        break
    reply(protocolVersion=1,sessionId='s',thread={'id':'s'},state={'session':{'id':'s'}})
"#;

async fn service(
    pending: bool,
) -> (
    AcpMcpBinding,
    mpsc::UnboundedReceiver<Value>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let route = post(
        move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
            let tx = tx.clone();
            async move {
                assert_eq!(headers.get("authorization").unwrap(), "Bearer test-me");
                assert_eq!(body["method"], "nacho/decision");
                tx.send(body["params"].clone()).unwrap();
                let answer = if pending {
                    json!({"status":"pending"})
                } else {
                    json!({"status":"resolved","action_id":"always","answers":[{"step_id":"answer","text":"42"}]})
                };
                Json(json!({"jsonrpc":"2.0","id":1,"result":answer}))
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://localhost:{}/mcp",
        listener.local_addr().unwrap().port()
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/mcp", route))
            .await
            .unwrap();
    });
    let binding = AcpMcpBinding {
        url,
        token: "test-me".into(),
        server_name: "nacho".into(),
    };
    (binding, rx, server)
}

#[tokio::test]
async fn four_harnesses_exchange_real_decisions_and_reject_misdirected_requests() {
    let (mcp, mut rx, server) = service(false).await;
    for name in ["acp", "codex", "claude", "vibe"] {
        let frames = super::events::simulate_with(name, PEER, Some(mcp.clone())).await;
        let end = frames.last().unwrap();
        assert_eq!(end["type"], "done", "{name}: {frames:?}");
        assert_eq!(end["answer"], name, "{frames:?}");
        let mut count = 0;
        while let Ok(body) = rx.try_recv() {
            count += 1;
            let kind = &body["dialog"]["kind"];
            if kind["kind"] == "approval" {
                assert_eq!(kind["actions"][0]["label"], "Allow Always");
                assert_eq!(kind["actions"][0]["style"], "primary");
                assert_eq!(kind["actions"][1]["label"], "Allow Once");
            }
        }
        assert_eq!(count, if name == "acp" { 2 } else { 1 });
    }
    server.abort();
}

#[tokio::test]
async fn cancellation_retires_only_the_matching_dialog_without_delivering_late_answers() {
    let (binding, mut rx, server) = service(true).await;
    let mut req = super::mock_acp_turn_req("s", "agent", "mock", vec![]);
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut disabled = Decisions::new(&state, &req);
    assert!(!disabled.ask(&json!(8), Value::Null, Value::clone));
    req.mcp = Some(binding);
    let mut broker = Decisions::new(&state, &req);
    let inbound = async {
        assert!(broker.ask(&json!("one"), json!({}), |value| json!({"one":value})));
        let one = rx.recv().await.unwrap();
        assert!(broker.ask(&json!("two"), json!({}), |value| json!({"two":value})));
        let two = rx.recv().await.unwrap();
        assert_ne!(one["request_id"], two["request_id"]);
        broker.cancel(&json!("one"), true);
        assert_eq!(broker.next().await.unwrap(), json!({"one":null}));
        let dismissed = rx.recv().await.unwrap();
        assert_eq!(dismissed["request_id"], one["request_id"]);
        assert_eq!(dismissed["action"], "cancel");
        broker.close().await;
        let second = rx.recv().await.unwrap();
        assert_eq!(second["request_id"], two["request_id"]);
        assert_eq!(second["action"], "cancel");
    };
    tokio::time::timeout(Duration::from_secs(5), inbound)
        .await
        .unwrap();
    server.abort();
}

#[tokio::test]
async fn idle_reader_drains_full_pipe_and_marks_overflow_before_live_input() {
    use tokio::io::AsyncWriteExt;
    let (mut output, input) = tokio::io::duplex(256);
    let mut inbox = crate::inbox::Inbox::new(input);
    let (tx, mut rx) = mpsc::unbounded_channel();
    inbox.park();
    for id in 1..=1200 {
        output
            .write_all(format!("{{\"id\":{id}}}\n").as_bytes())
            .await
            .unwrap();
    }
    tokio::task::yield_now().await;
    let older = inbox.wake(&tx).await;
    assert_eq!(older.last().unwrap()["id"], 1200);
    assert_eq!(rx.try_recv().unwrap()["kind"], "stream_gap");
    output.write_all(b"next\n").await.unwrap();
    assert_eq!(inbox.next_line().await.unwrap().unwrap(), "next");
}

#[tokio::test]
async fn vibe_resume_finishes_one_pending_callback_before_the_new_turn() {
    let (binding, mut rx, server) = service(false).await;
    let script=PEER.replace("    if meth=='turn/start':",r#"    if meth=='session/resume':
        cb={'sessionId':'s','turnId':'prev','id':'e','callbackId':'cb','title':'Continue?','state':{'status':'open'},'detail':{'kind':'approval','choices':['approve','deny','approve_permanently'],'effect':{'kind':'write'}}}
        assert ask('callback/call',callback=cb)['result']['accepted']
        reply(state={'session':{'id':'s'},'eventId':8,'turns':[{'id':'prev','status':'in_progress'}],'activeCallbacks':[cb]})
        a=receive()
        assert a['method']=='callback/result' and a['params']['result']['callbackId']=='cb'
        send(jsonrpc='2.0',id=a['id'],result={'accepted':True})
        event('turn/completed',sessionId='s',eventId=9,turn={'id':'prev','status':'completed','finalAnswer':'not current'})
        assert receive()['method']=='turn/start'
        send(jsonrpc='2.0',id=a['id']+1,result={'turn':{'id':'t'}})
        event('turn/completed',sessionId='s',eventId=10,turn={'id':'t','status':'completed','finalAnswer':'current'})
        break
    if meth=='turn/start':"#);
    let frames = super::events::simulate_with("vibe-resume", &script, Some(binding)).await;
    assert_eq!(frames.last().unwrap()["answer"], "current", "{frames:?}");
    assert_eq!(
        frames
            .iter()
            .filter(|v| v["kind"] == "resumed_turn")
            .count(),
        1
    );
    assert_eq!(std::iter::from_fn(|| rx.try_recv().ok()).count(), 1);
    server.abort();
}

#[tokio::test]
async fn vibe_without_callbacks_declines_calls_and_replies_to_other_client_methods() {
    let catalog: Value = serde_json::from_str(include_str!("wire-tags.json")).unwrap();
    let methods = &catalog["Vibe app-server"]["Reverse request"];
    let script=PEER.replace("    if meth=='turn/start':",&format!(r#"    if meth=='turn/start':
        reply(turn={{'id':'t'}})
        for name in {methods}:
            a=ask(name,callback={{'callbackId':'cb','sessionId':'s','detail':{{'kind':'approval'}}}})
            if name=='callback/call':
                assert a['result']=={{'accepted':False,'callbackId':'cb'}}
            else:
                assert a['error']['code']=='method_not_found'
        event('turn/completed',sessionId='s',turn={{'id':'t','status':'completed','finalAnswer':'ok'}})
        break
    if meth=='turn/start':"#));
    let frames = super::events::simulate_with("vibe", &script, None).await;
    assert_eq!(frames.last().unwrap()["answer"], "ok", "{frames:?}");
}
