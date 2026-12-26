use crate::state::ProxyState;
use nacho_contracts::acp_remote::{AcpJsonlDialect, AcpProtocol};
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

#[tokio::test(start_paused = true)]
async fn pause_waits_for_inflight_mcp_then_interrupts_cleanly() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = super::sample_req("test", AcpProtocol::JsonRpcThreadStream, Default::default());
    let sid = &req.session_id;
    let (cancel, rx) = oneshot::channel();
    let (_access, boundary) = state.register_turn(&req, cancel).await;
    let _route = state.bind_mcp_route("rpc-test", sid, req.mcp.clone().unwrap());
    let guard = state.enter_mcp(sid, true).await.unwrap().unwrap();
    assert!(!state.pause_session(sid, Some("3"), 20000, false).await);
    assert!(state.pause_session(sid, Some("2"), 20000, false).await);
    let body = json!({"id":5,"method":"tools/call","params":{"name":"test"}}).to_string();
    let res = crate::mcp_gateway::handle(state.clone(), "rpc-test".into(), body.into()).await;
    let bytes = axum::body::to_bytes(res.into_body(), 1024).await.unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["result"]["isError"], true);
    let run = boundary.run(&state, &req, async {
        rx.await.unwrap();
        Ok(crate::turn::Reply::success("partial".into()))
    });
    tokio::pin!(run);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut run)
            .await
            .is_err()
    );
    drop(guard);
    let reply = tokio::time::timeout(Duration::from_millis(250), run)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.answer, "partial");
    assert_eq!(reply.stop.unwrap().reason, "paused_for_update");
}

#[tokio::test(start_paused = true)]
async fn pause_escalates_after_grace_timeout() {
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let req = super::sample_req("test", AcpProtocol::AcpStdio, Default::default());
    let (cancel, rx) = oneshot::channel();
    let (_access, boundary) = state.register_turn(&req, cancel).await;
    let _guard = state
        .enter_mcp(&req.session_id, true)
        .await
        .unwrap()
        .unwrap();
    assert!(state.pause_session(&req.session_id, None, 500, false).await);
    let now = tokio::time::Instant::now();
    let reply = boundary
        .run(&state, &req, async {
            rx.await.unwrap();
            Err("turn cancelled".into())
        })
        .await
        .unwrap();
    assert_eq!(now.elapsed(), Duration::from_millis(500));
    assert!(reply.stop.unwrap().retryable);
}

const SERVER: &str = r#"#!/usr/bin/env python3
import sys,json,time,pathlib
def send(**v): print(json.dumps(v),flush=True)
def wait():
    pathlib.Path(__file__+'.ready').touch()
    msg=json.loads(next(sys.stdin))
    time.sleep(0.2)
    return msg
def flushed(): pathlib.Path(__file__+'.flushed').touch()
for line in sys.stdin:
    m=json.loads(line)
    if m.get('type')=='user':
        send(type='system',subtype='init',session_id='s')
        msg=wait()
        assert msg['type']=='control_request' and msg['request']==dict(subtype='interrupt',cancel_queued=True)
        flushed()
        send(type='result',subtype='success',result='saved',session_id='s')
        break
    if 'id' not in m: continue
    def reply(**v): send(jsonrpc='2.0',id=m['id'],result=v)
    if m['method']=='session/prompt':
        assert wait()['method']=='session/cancel'
        flushed()
        reply(stopReason='cancelled')
        break
    if m['method']=='turn/start':
        reply(turn=dict(id='t'))
        assert wait()['method']=='turn/interrupt'
        flushed()
        params=dict(threadId='s') if 'threadId' in m['params'] else dict(sessionId='s',eventId=1)
        send(jsonrpc='2.0',method='turn/completed',params=dict(turn=dict(id='t',status='interrupted'),**params))
        break
    reply(protocolVersion=1,sessionId='s',thread={'id':'s'},state={'session':{'id':'s'}})
next(sys.stdin)
"#;

async fn exercise(name: &str) {
    let path = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    std::fs::write(&path, SERVER).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut req = super::mock_acp_turn_req(name, name, path.to_str().unwrap(), vec![]);
    match name {
        "claude" => {
            req.harness.protocol = AcpProtocol::CliJsonStream;
            req.harness.launch.jsonl_dialect = AcpJsonlDialect::AssistantContentStream;
            req.harness.launch.persistent_stdin_turns = true;
        }
        "vibe" => req.harness.launch.session_server_command = Some(path.display().to_string()),
        "codex" => req.harness.protocol = AcpProtocol::JsonRpcThreadStream,
        _ => {}
    }
    let (tx, mut frames) = mpsc::unbounded_channel();
    let (cancel, rx) = oneshot::channel();
    let (_access, boundary) = state.register_turn(&req, cancel).await;
    let pause = async {
        while !path.with_extension("ready").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(state.pause_session(name, None, 20000, false).await);
    };
    let run = boundary.run(&state, &req, crate::run_harness(&state, &req, &tx, rx));
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(7), async { tokio::join!(run, pause) })
            .await
            .unwrap();
    crate::finish_turn(&state, &req, None, result, &tx).await;
    let end = std::iter::from_fn(|| frames.try_recv().ok())
        .last()
        .unwrap();
    assert_eq!(end["stop_reason"], "paused_for_update", "{name}: {end}");
    assert_eq!(end["external_session_id"], "s", "{name}");
    assert_eq!(end["retryable"], true);
    assert!(!state.pause_session(name, None, 0, true).await);
    drop(_access);
    assert!(!state.busy().await);
    assert!(state.command_lock(&req.harness.command).try_write().is_ok());
    for file in [
        path.with_extension("flushed"),
        path.with_extension("ready"),
        path,
    ] {
        std::fs::remove_file(file).unwrap();
    }
}

#[tokio::test]
async fn claude_persistent_cli_pause_drains_result_before_exit() {
    exercise("claude").await;
}
#[tokio::test]
async fn acp_stdio_pause_drains_prompt() {
    exercise("acp").await;
}
#[tokio::test]
async fn thread_rpc_pause_drains_completed() {
    exercise("codex").await;
}
#[tokio::test]
async fn session_server_pause_drains_completed() {
    exercise("vibe").await;
}
