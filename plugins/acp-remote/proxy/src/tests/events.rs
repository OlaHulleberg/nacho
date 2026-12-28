use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use nacho_contracts::acp_remote::{AcpJsonlDialect, AcpProtocol};
use nacho_contracts::llm::PermissionMode;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::acp_events::AcpEvents;
use crate::claude_events::ClaudeEvents;
use crate::codex_events::CodexEvents;
use crate::state::ProxyState;
use crate::turn::Events;

const PEER: &str = r#"#!/usr/bin/env python3
import sys,json
def send(**v): print(json.dumps(v),flush=True)
for line in sys.stdin:
    m=json.loads(line)
    if m.get('type')=='user':
        send(type='assistant',message={'content':[{'type':'text','text':'partial'}]})
        send(type='result',subtype='error_max_turns',is_error=True,errors=['limit'])
        break
    if 'id' not in m:continue
    meth=m['method']
    def reply(**r):send(jsonrpc="2.0",id=m['id'],result=r)
    def event(method,**params):send(jsonrpc="2.0",method=method,params=params)
    if meth=='session/prompt':
        event('session/update',sessionId='foreign',update={'sessionUpdate':'agent_message_chunk','content':{'type':'text','text':'foreign'}})
        reply(stopReason='cancelled')
        break
    elif meth=='turn/start':
        if 'threadId' in m['params']:
            event('turn/completed',threadId='s',turn={'id':'stale','status':'completed'})
            event('item/agentMessage/delta',threadId='s',turnId='t',itemId='i',delta='partial')
            reply(turn={'id':'t'})
            event('turn/completed',threadId='s',turn={'id':'t','status':'failed','error':{'message':'limit'}})
        else:
            event('history/entryAdded',sessionId='s',eventId=1,turnId='t',entry={'turnId':'t','role':'assistant','type':'message','id':'a','content':[{'type':'text','text':'old'}]})
            reply(turn={'id':'t'})
            for dup in range(2):
                event('history/entryUpdated',sessionId='s',eventId=2,turnId='t',entryId='a',patch=[{'op':'replace','path':'/content/0/text','value':'part'},{'op':'append','path':'/content/0/text','value':'ial'}])
            event('turn/completed',sessionId='s',eventId=3,turn={'id':'t','status':'completed','stopReason':'length'})
        break
    else:reply(protocolVersion=1,sessionId='s',thread={'id':'s'},state={'session':{'id':'s'}})
"#;

async fn simulate(name: &str, script: &str) -> Vec<Value> {
    simulate_with(name, script, None).await
}

pub(super) async fn simulate_with(
    name: &str,
    script: &str,
    mcp: Option<nacho_contracts::acp_remote::AcpMcpBinding>,
) -> Vec<Value> {
    let path = std::env::temp_dir().join(crate::state::random_hex_secret().unwrap());
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let state = ProxyState::try_new(None, 300, false).unwrap();
    let mut req = super::mock_acp_turn_req(name, name, path.to_str().unwrap(), vec![]);
    if mcp.is_some() {
        req.permission_mode = PermissionMode::Supervised;
        req.mcp = mcp;
    }
    match name {
        "claude" | "ephemeral" => {
            req.harness.protocol = AcpProtocol::CliJsonStream;
            req.harness.launch.jsonl_dialect = AcpJsonlDialect::AssistantContentStream;
            req.harness.launch.persistent_stdin_turns = name == "claude";
            req.ephemeral = name == "ephemeral";
        }
        "vibe" | "vibe-resume" => {
            req.harness.launch.session_server_command = Some(path.display().to_string());
            if name == "vibe-resume" {
                req.external_session_id = Some("s".into());
                req.fresh = false;
            }
        }
        "codex" => req.harness.protocol = AcpProtocol::JsonRpcThreadStream,
        _ => {}
    }
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (_cx, cancel) = oneshot::channel();
    let result = tokio::time::timeout(
        Duration::from_secs(8),
        crate::run_harness(&state, &req, &tx, cancel),
    )
    .await
    .unwrap();
    crate::finish_turn(&state, &req, None, result, &tx).await;
    std::fs::remove_file(path).unwrap();
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[tokio::test]
async fn vibe_initialize_identifies_acp_entrypoint() {
    let script = PEER.replace(
        "    meth=m['method']",
        r#"    meth=m['method']
    if meth=='initialize':
        entrypoint=m['params']['clientInfo'].get('entrypoint')
    if meth=='session/start':
        assert entrypoint=='acp', entrypoint"#,
    );
    let frames = simulate("vibe", &script).await;
    assert_eq!(frames.last().unwrap()["answer"], "partial", "{frames:?}");
}

#[tokio::test]
async fn four_wire_failures_are_not_successes() {
    for (name, reason, text) in [
        ("acp", "cancelled", ""),
        ("codex", "failed", "partial"),
        ("claude", "max_turn_requests", "partial"),
        ("vibe", "max_tokens", "partial"),
    ] {
        let frames = simulate(name, PEER).await;
        let end = frames.last().unwrap();
        assert_eq!(end["type"], "error", "{name}: {frames:?}");
        assert_eq!(end["stop_reason"], reason, "{name}: {frames:?}");
        assert_eq!(end["answer"], text, "{name}: {frames:?}");
        assert!(
            !frames
                .iter()
                .any(|v| v["type"] == "done" || v["text"] == "foreign")
        );
    }
}

#[tokio::test]
async fn eof_garbage_and_nonzero_exit_do_not_supply_answers() {
    let script = PEER.replace(
        "send(type='result',subtype='error_max_turns',is_error=True,errors=['limit'])",
        "print('garbage');sys.exit(2)",
    );
    let frames = simulate("claude", &script).await;
    let end = frames.last().unwrap();
    assert_eq!(end["stop_reason"], "failed", "{frames:?}");
    assert_eq!(end["answer"], "partial");
}

#[tokio::test]
async fn gap_adopts_snapshot_once_without_repeating_the_prompt() {
    let script = PEER.replace("eventId=3,turn=", "eventId=5,turn=")
        .replace("        break\n    else:reply",r#"    elif meth=='session/read':
        reply(state={'session':{'id':'s'},'eventId':5,'history':[{'turnId':'t','type':'message','role':'assistant','id':'a','content':[{'type':'text','text':'fixed'}]}],'turns':[{'id':'t','status':'completed'}]})
        break
    else:reply"#);
    let frames = simulate("vibe", &script).await;
    let end = frames.last().unwrap();
    assert_eq!(end["type"], "done", "{frames:?}");
    assert_eq!(end["answer"], "fixed");
    assert_eq!(
        frames.iter().filter(|v| v["kind"] == "stream_gap").count(),
        1
    );
}

fn capture(f: impl FnOnce(&Events)) -> Vec<Value> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    f(&tx);
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[test]
fn acp_sparse_patches_preserve_identity_and_child_boundaries() {
    let frames = capture(|tx| {
        let mut events = AcpEvents::default();
        for update in [
            json!({"sessionUpdate":"agent_message_chunk","content":{"text":"root"}}),
            json!({"sessionUpdate":"agent_message_chunk","content":{"text":"child"},"_meta":{"opencode/child-session":{"id":"c"}}}),
            json!({"sessionUpdate":"tool_call","title":"edit","status":"pending","toolCallId":"a"}),
            json!({"sessionUpdate":"tool_call","title":"edit","status":"completed","toolCallId":"b"}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","rawInput":{"path":"x"},"status":"in_progress"}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","locations":[{"path":"x"}],"status":"in_progress"}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"failed","content":[{"type":"diff","path":"x"}]}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"a","status":"completed"}),
        ] {
            events.observe(
                tx,
                "s",
                &json!({"method":"session/update","params":{"sessionId":"s","update":update}}),
            );
        }
    });
    assert_eq!(
        frames.iter().filter(|v| v["type"] == "tool_call").count(),
        2
    );
    assert_eq!(
        frames.iter().filter(|v| v["type"] == "tool_result").count(),
        2
    );
    assert_eq!(
        frames
            .iter()
            .find(|v| v["type"] == "assistant_segment")
            .unwrap()["text"],
        "root"
    );
    let last = frames.last().unwrap();
    assert_eq!(last["tool"], "edit");
    assert_eq!(last["call_id"], "a");
    assert_eq!(last["ok"], false);
    assert_eq!(last["arguments"]["path"], "x");
    assert_eq!(last["output"][0]["type"], "diff");
}

#[test]
fn acp_always_stays_first_and_permission_modes_are_unchanged() {
    let reply = |kind: &str, mode| {
        let p = json!({"toolCall":{"kind":kind},"options":[
            {"kind":"allow_once","optionId":"one"},{"kind":"allow_always","optionId":"all"},
            {"kind":"reject_once","optionId":"no"}]});
        crate::acp_stdio::build_agent_request_reply(
            &json!(1),
            "session/request_permission",
            Some(&p),
            mode,
            false,
        )["result"]["outcome"]["optionId"]
            .clone()
    };
    assert_eq!(reply("read", PermissionMode::Supervised), "all");
    assert_eq!(reply("execute", PermissionMode::Auto), "all");
    assert_eq!(reply("execute", PermissionMode::Supervised), "no");
    assert_eq!(reply("edit", PermissionMode::AutoAcceptEdits), "all");
}

#[test]
fn codex_reconciles_ids_and_discards_only_raw_reasoning() {
    let frames = capture(|tx| {
        let mut c = CodexEvents::default();
        for (method, p) in [
            (
                "error",
                json!({"willRetry":true,"error":{"message":"retry"}}),
            ),
            ("item/reasoning/textDelta", json!({"delta":"private"})),
            ("item/reasoning/summaryTextDelta", json!({"delta":"public"})),
            (
                "item/agentMessage/delta",
                json!({"itemId":"a","delta":"old"}),
            ),
            ("item/agentMessage/delta", json!({"itemId":"b","delta":"!"})),
            (
                "item/completed",
                json!({"item":{"type":"agentMessage","id":"a","text":"new"}}),
            ),
        ] {
            c.observe(tx, &json!({"method":method,"params":p}));
        }
        let reply = c.finish(tx, "t", &json!({"status":"completed"}));
        assert!(reply.stop.is_none());
        assert_eq!(reply.answer, "new!");
    });
    assert!(!format!("{frames:?}").contains("private"));
    assert!(frames.iter().any(|v| v["detail"] == "public"));
}

#[test]
fn reverse_request_shapes_are_method_specific() {
    let reply = |m| {
        crate::thread_rpc::server_reply(
            &json!({"id":1,"method":m,"params":{}}),
            PermissionMode::Auto,
            true,
        )
    };
    for method in [
        "item/fileChange/requestApproval",
        "item/commandExecution/requestApproval",
    ] {
        assert_eq!(reply(method)["result"]["decision"], "decline");
    }
    assert_eq!(
        reply("item/tool/requestUserInput")["result"],
        json!({"answers":{}})
    );
    assert_eq!(
        reply("mcpServer/elicitation/request")["result"]["action"],
        "cancel"
    );
    assert_eq!(
        reply("item/permissions/requestApproval")["result"]["scope"],
        "turn"
    );
    assert_eq!(reply("item/tool/call")["result"]["success"], false);
    for method in ["execCommandApproval", "applyPatchApproval"] {
        assert_eq!(reply(method)["result"]["decision"], "abort");
    }
    for method in [
        "account/chatgptAuthTokens/refresh",
        "attestation/generate",
        "unknown",
    ] {
        assert_eq!(reply(method)["error"]["code"], -32601);
    }
}

#[test]
fn claude_merges_input_and_full_result_without_repeating_a_tool() {
    let frames = capture(|tx| {
        let mut c = ClaudeEvents::default();
        let tool = json!({"type":"tool_use","name":"read","id":"x","input":{}});
        for event in [
            json!({"type":"message_start","message":{"id":"m"}}),
            json!({"type":"content_block_start","index":0,"content_block":tool}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"a\":1}"}}),
            json!({"type":"content_block_stop","index":0}),
        ] {
            c.observe(tx, &json!({"type":"stream_event","event":event}));
        }
        let mut full = tool;
        full["input"] = json!({"a":1});
        c.observe(
            tx,
            &json!({"type":"assistant","message":{"id":"m","content":[full]}}),
        );
        c.observe(tx,&json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"x","content":"failed","is_error":true}]}}));
    });
    assert_eq!(frames.len(), 3, "{frames:?}");
    assert_eq!(frames[0]["type"], "tool_call");
    assert_eq!(frames[1]["arguments"]["a"], 1);
    assert_eq!(frames[2]["type"], "tool_result");
    assert_eq!(frames[2]["ok"], false);
}

#[test]
fn vibe_atomic_patch_handles_arrays_and_escaped_keys() {
    let a = json!({"x/a":["a","b"],"b":{"~":"value"}});
    let patch = json!([
        {"op":"test","path":"/b/~0","value":"value"},{"op":"remove","path":"/b/~0"},
        {"op":"add","path":"/x~1a/1","value":"other"},{"op":"append","path":"/x~1a/2","value":"!"}
    ]);
    assert_eq!(
        crate::vibe_patch::apply(&a, &patch).unwrap(),
        json!({"x/a":["a","other","b!"],"b":{}})
    );
    assert!(
        crate::vibe_patch::apply(&a, &json!([{"op":"test","path":"/b/~0","value":"wrong"}]))
            .is_none()
    );
}

#[test]
fn acp_keeps_raw_output_separate_from_replaced_content_and_explicit_nulls() {
    let frames = capture(|tx| {
        let mut events = AcpEvents::default();
        for u in [
            json!({"sessionUpdate":"tool_call","toolCallId":"c","title":"Display","rawInput":{"path":"x"},"rawOutput":"structured"}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"c","content":[{"type":"diff"}],"name":"command","rawInput":null}),
            json!({"sessionUpdate":"tool_call_update","toolCallId":"c","content":[],"status":"completed"}),
        ] {
            events.observe(
                tx,
                "s",
                &json!({"method":"session/update","params":{"sessionId":"s","update":u}}),
            );
        }
    });
    let end = frames.last().unwrap();
    assert_eq!(end["tool"], "Display");
    assert_eq!(end["name"], "command");
    assert_eq!(end["arguments"], Value::Null);
    assert_eq!(end["output"], "structured");
    assert_eq!(end["content"], json!([]));
}

#[test]
fn claude_reconciles_separate_blocks_retractions_and_nested_tool_ids() {
    let frames = capture(|tx| {
        let mut c = ClaudeEvents::default();
        for (uuid, text) in [("1", "one"), ("1", "one"), ("2", "two"), ("3", "bad")] {
            let v = json!({"type":"assistant","uuid":uuid,"message":{"id":"m","content":[{"type":"text","text":text}]}});
            c.observe(tx, &v);
        }
        for parent in [Value::Null, json!("agent")] {
            let call = json!({"type":"tool_use","name":"example","id":"c","input":{"arg":parent}});
            c.observe(tx,&json!({"type":"assistant","parent_tool_use_id":parent,"message":{"id":"m","content":[call]}}));
        }
        for parent in [json!("agent"), Value::Null] {
            let result = json!({"type":"tool_result","tool_use_id":"c","content":"text"});
            c.observe(
                tx,
                &json!({"type":"user","parent_tool_use_id":parent,"message":{"content":[result]}}),
            );
        }
        c.observe(tx,&json!({"type":"system","subtype":"model_refusal_fallback","retracted_message_uuids":["3"]}));
        c.observe(tx,&json!({"type":"assistant","uuid":"4","message":{"id":"m2","content":[{"type":"text","text":"old"}]}}));
        c.observe(tx,&json!({"type":"assistant","uuid":"5","supersedes":["4"],"message":{"id":"m3","content":[{"type":"text","text":"new"}]}}));
        let end = c
            .observe(tx, &json!({"type":"result","subtype":"success"}))
            .unwrap();
        assert_eq!(end.answer, "new");
    });
    let ids: Vec<_> = frames
        .iter()
        .filter(|v| v["type"] == "tool_result")
        .map(|v| v["call_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["agent:c", "c"]);
    let segment = frames
        .iter()
        .find(|v| v["type"] == "assistant_segment")
        .unwrap();
    let revised = frames
        .iter()
        .find(|v| v["kind"] == "segment_revision")
        .unwrap();
    assert_eq!(segment["text"], "onetwobad");
    assert_eq!(revised["data"]["text"], "onetwo");
    assert_eq!(revised["data"]["segment_id"], segment["segment_id"]);
}

#[test]
fn codex_command_progress_failure_and_generated_image_have_one_terminal_result() {
    let frames = capture(|tx| {
        let mut c = CodexEvents::default();
        for (m, p) in [
            (
                "item/started",
                json!({"item":{"id":"a","type":"commandExecution","command":"echo"}}),
            ),
            (
                "item/commandExecution/outputDelta",
                json!({"itemId":"a","delta":"oops"}),
            ),
            (
                "item/completed",
                json!({"item":{"id":"a","type":"commandExecution","exitCode":1,"command":"echo"}}),
            ),
            (
                "item/completed",
                json!({"item":{"id":"b","type":"imageGeneration","result":"data:image/png;base64,QUJD"}}),
            ),
            (
                "item/completed",
                json!({"item":{"id":"c","type":"collabAgentToolCall","status":"interrupted"}}),
            ),
        ] {
            c.observe(tx, &json!({"method":m,"params":p}));
        }
        let done = c.finish(tx, "t", &json!({"status":"completed"}));
        assert!(done.stop.is_none());
    });
    let results: Vec<_> = frames
        .iter()
        .filter(|v| v["type"] == "tool_result")
        .collect();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["arguments"]["command"], "echo");
    assert_eq!(results[0]["output"], "oops");
    assert_eq!(results[0]["result"]["output"], "oops");
    assert_eq!(results[0]["ok"], false);
    assert_eq!(results[1]["content"][0]["data"], "QUJD");
    assert_eq!(results[1].to_string().matches("QUJD").count(), 1);
    assert_eq!(results[2]["status"], "cancelled");
}

#[test]
fn vibe_stats_do_not_change_patch_targets_and_failures_keep_usage() {
    use crate::vibe_events::{Projection, Session, Step};
    let frames = capture(|tx| {
        let mut session = Session::default();
        session.adopt(&json!({"session":{"id":"s","tokenUsage":{"inputTokens":7,"outputTokens":3,"totalTokens":10}}}));
        let mut projection = Projection::new(session, "t");
        let mut steering = crate::steering::Steering::detached(tx);
        let patch = json!([{"op":"replace","path":"/tokenUsage/totalTokens","value":26},
            {"op":"replace","path":"/tokenUsage/inputTokens","value":18},{"op":"replace","path":"/tokenUsage/outputTokens","value":8}]);
        for (method, p) in [
            (
                "session/statsUpdated",
                json!({"eventId":1,"stats":{"sessionPromptTokens":18,"sessionCompletionTokens":8,"contextTokens":16}}),
            ),
            ("session/updated", json!({"eventId":2,"patch":patch})),
            ("warning", json!({"warning":{"message":"read failed"}})),
            (
                "history/entryAdded",
                json!({"eventId":3,"entry":{"turnId":"t","id":"e","type":"effect","title":"Read","state":{"status":"in_progress"}}}),
            ),
            (
                "history/entryUpdated",
                json!({"eventId":4,"entryId":"e","patch":[{"op":"replace","path":"/state","value":{"status":"failed","error":"missing"}}]}),
            ),
        ] {
            let step = projection.observe(tx, &json!({"method":method,"params":p}), &mut steering);
            assert!(matches!(step, Step::Next), "{method}");
        }
        assert!(matches!(
            projection.observe(tx, &json!({"method":"connection/resync"}), &mut steering),
            Step::Recover
        ));
        let (_, reply) =
            projection.finish(tx, &json!({"status":"failed","error":{"message":"error"}}));
        assert_eq!(reply.stop.unwrap().reason, "failed");
    });
    let usage = frames.iter().find(|v| v["type"] == "usage").unwrap();
    assert_eq!(usage["input_tokens"], 18);
    assert_eq!(usage["token_baseline"]["input_tokens"], 7);
    assert_eq!(usage["context_used"], 16);
    assert!(frames.iter().any(|v| v["data"]["message"] == "read failed"));
    assert!(
        frames
            .iter()
            .any(|v| v["type"] == "tool_result" && v["ok"] == false && v["output"] == "missing")
    );
}

#[tokio::test]
async fn claude_queued_results_and_unsuccessful_exit_preserve_output() {
    let scripted=PEER.replace("send(type='result',subtype='error_max_turns',is_error=True,errors=['limit'])",
        "send(type='result',subtype='success',queued_turn_count=1,result='first')\n        send(type='result',subtype='success',queued_turn_count=0,result='last')");
    let frames = simulate("claude", &scripted).await;
    assert_eq!(
        frames
            .iter()
            .filter(|v| v["type"] == "assistant_segment" && v["text"] == "first")
            .count(),
        1
    );
    assert_eq!(frames.last().unwrap()["answer"], "last");
    let frames = simulate(
        "ephemeral",
        &scripted
            .replace(
                "for line in sys.stdin:",
                "for line in [json.dumps({'type':'user'})]:",
            )
            .replace(
                "        break\n    if 'id'",
                "        sys.exit(3)\n    if 'id'",
            ),
    )
    .await;
    let end = frames.last().unwrap();
    assert_eq!(end["answer"], "last", "{frames:?}");
    assert_eq!(end["stop_reason"], "failed");
}

#[test]
fn acp_descendants_keep_their_parent_and_never_become_main_output() {
    let frames = capture(|tx| {
        let mut state = AcpEvents::default();
        let frame = |session: &str, update: Value| json!({"method":"session/update","params":{"sessionId":session,"update":update}});
        let talk = |text: &str| json!({"sessionUpdate":"agent_message_chunk","messageId":"t","content":{"type":"text","text":text}});
        let announce = |id: &str| json!({"sessionUpdate":"subagent_update","sessionId":id,"title":id,"state":{"state":"running"}});
        let foreign = frame("c", talk("stale"));
        assert!(!state.tree.owns(&foreign, "r"));
        state.observe(tx, "r", &foreign);
        state.observe(tx, "r", &frame("r", announce("c")));
        state.observe(tx, "r", &frame("c", announce("grand")));
        state.observe(tx, "r", &frame("r", announce("grand")));
        state.observe(
            tx,
            "r",
            &frame(
                "r",
                json!({"sessionUpdate":"subagent_update","sessionId":"c","state":null}),
            ),
        );
        let _ = state.take_turn();
        assert!(state.tree.owns(&foreign, "r"));
        state.observe(tx, "r", &frame("c", talk("child")));
        state.observe(tx, "r", &frame("grand", talk("grandchild")));
        state.observe(tx,"r",&frame("grand",json!({"sessionUpdate":"tool_call","toolCallId":"x","title":"Read","status":"completed"})));
        state.observe(tx, "r", &frame("r", talk("main")));
        let answer =
            state
                .take_turn()
                .finish(tx, "r", &json!({"result":{"stopReason":"end_turn"}}));
        assert_eq!(answer.answer, "main");
        assert!(!state.tree.owns(&foreign, "replacement"));
    });
    assert!(!format!("{frames:?}").contains("stale"));
    assert_eq!(
        frames
            .iter()
            .filter(|v| v["data"]["title"] == "grand")
            .count(),
        1
    );
    assert!(
        frames
            .iter()
            .any(|v| v["data"]["title"] == "c" && v["data"]["state"].is_null())
    );
    assert!(
        frames
            .iter()
            .any(|v| v["call_id"] == "grand:x" && v["parent_id"] == "grand")
    );
    assert!(
        frames
            .iter()
            .any(|v| v["data"]["update"]["content"]["text"] == "grandchild")
    );
}

#[test]
fn running_output_uses_increments_then_replaces_on_correction() {
    let frames = capture(|tx| {
        use crate::vibe_events::{Projection, Session};
        let mut events = Projection::new(Session::default(), "t");
        let mut steering = crate::steering::Steering::detached(tx);
        let entry = json!({"turnId":"t","id":"e","type":"effect","title":"Inspect",
            "state":{"status":"running","outputText":"will "}});
        events.observe(
            tx,
            &json!({"method":"history/entryAdded","params":{"entry":entry}}),
            &mut steering,
        );
        for (op, path, value) in [
            ("append", "/state/outputText", "change"),
            ("replace", "/state/outputText", "final"),
            ("replace", "/state/status", "completed"),
        ] {
            let patch = json!([{"op":op,"path":path,"value":value}]);
            events.observe(
                tx,
                &json!({"method":"history/entryUpdated","params":{"entryId":"e","patch":patch}}),
                &mut steering,
            );
        }
    });
    assert_eq!(frames.len(), 5, "{frames:?}");
    assert_eq!(frames[1]["output_delta"], "will ");
    assert_eq!(frames[2]["output_delta"], "change");
    assert!(frames[2]["state"]["outputText"].is_null());
    assert_eq!(frames[3]["output_snapshot"], "final");
    assert_eq!(frames[4]["type"], "tool_result");
    assert_eq!(frames[4]["output"], "final");
}

#[tokio::test]
async fn legacy_item_only_scripts_require_a_clean_exit_and_framed_turns_require_a_result() {
    use nacho_contracts::acp_remote::{AcpHarnessLaunchSpec, AcpJsonlDialect, AcpProtocol};
    let state = crate::state::ProxyState::try_new(None, 300, false).unwrap();
    let req = super::sample_req(
        "script",
        AcpProtocol::CliJsonStream,
        AcpHarnessLaunchSpec {
            jsonl_dialect: AcpJsonlDialect::ThreadItemStream,
            ..Default::default()
        },
    );
    let (tx, _) = mpsc::unbounded_channel();
    for (started, exit, ok) in [
        (false, None, true),
        (true, None, false),
        (false, Some("exit 3"), false),
    ] {
        let mut collector = crate::cli_stream::StreamCollector::default();
        if started {
            crate::cli_stream::process_json(
                &state,
                &req,
                &json!({"type":"turn.started"}),
                &tx,
                &mut collector,
            )
            .await;
        }
        let msg = json!({"type":"item.completed","item":{"type":"agent_message","text":"text"}});
        crate::cli_stream::process_json(&state, &req, &msg, &tx, &mut collector).await;
        let reply = collector.finish(&tx, exit.map(str::to_owned));
        assert_eq!(reply.answer, "text");
        assert_eq!(reply.stop.is_none(), ok);
    }
}

#[test]
fn one_shot_usage_counts_only_new_tokens_and_includes_reasoning() {
    let usage = |frame| {
        let (tx, mut rx) = mpsc::unbounded_channel();
        tx.send(frame).unwrap();
        crate::turn::usage(&mut rx).unwrap()
    };
    let cumulative = usage(json!({"type":"usage","token_scope":"session",
        "input_tokens":160,"output_tokens":31,"reasoning_tokens":9,"cached_input_tokens":37,"cache_write_tokens":11,
        "token_baseline":{"input_tokens":130,"output_tokens":26,"reasoning_tokens":4,"cached_input_tokens":21,"cache_write_tokens":9}}));
    assert_eq!(cumulative.prompt_tokens, 30);
    assert_eq!(cumulative.completion_tokens, 10);
    assert_eq!(cumulative.cache_read, 16);
    assert_eq!(cumulative.cache_write, 2);
    let turn = usage(
        json!({"type":"usage","input_tokens":7,"output_tokens":12,"reasoning_tokens":2,"token_baseline":{"input_tokens":1}}),
    );
    assert_eq!(turn.prompt_tokens, 7);
    assert_eq!(turn.completion_tokens, 14);
    let reset = usage(
        json!({"type":"usage","token_scope":"session","input_tokens":6,"output_tokens":10,
        "token_baseline":{"input_tokens":100,"output_tokens":8}}),
    );
    assert_eq!(reset.prompt_tokens, 6);
    assert_eq!(reset.completion_tokens, 10);
}

#[tokio::test]
async fn a_real_nonzero_exit_after_a_success_result_is_still_a_failure() {
    let script = r#"#!/usr/bin/env python3
import json,sys,os
next(sys.stdin)
print(json.dumps({'type':'result','subtype':'success','result':'partial'}),flush=True)
os._exit(7)
"#;
    let frames = simulate("claude", script).await;
    assert_eq!(frames.last().unwrap()["answer"], "partial");
    assert_eq!(frames.last().unwrap()["stop_reason"], "failed");
}

fn codex_web_search_frames() -> Vec<Value> {
    let url = "https://raw.example.com/org/repo/main/src/sync.rs";
    let find_url = "https://example.com/app.rs";
    capture(|tx| {
        let mut c = CodexEvents::default();
        let seq = [
            ("item/started", json!({"item":{"id":"w1","type":"webSearch","query":"","action":null}})),
            ("item/completed", json!({"item":{"id":"w1","type":"webSearch","query":url,
                "action":{"type":"openPage","url":url},
                "results":[{"type":"text_result","domain":"raw.example.com","url":url,"snippet":"Total lines: 858"}]}})),
            ("item/started", json!({"item":{"id":"w2","type":"webSearch","query":"","action":null}})),
            ("item/completed", json!({"item":{"id":"w2","type":"webSearch","query":"'on_key_down' in https://example.com/app.rs",
                "action":{"type":"findInPage","pattern":"on_key_down","url":find_url},
                "results":[{"type":"text_result","domain":"example.com","url":find_url,"snippet":"Line 42"}]}})),
            ("item/completed", json!({"item":{"id":"w3","type":"webSearch","query":"gpui android",
                "action":{"type":"search","query":"gpui android","queries":["gpui android","gpui apk"]},
                "results":[{"type":"text_result","title":"GPUI","domain":"docs.example.com","url":"https://docs.example.com","snippet":"GPU UI"}]}})),
        ];
        for (method, params) in seq {
            c.observe(tx, &json!({"method":method,"params":params}));
        }
        assert!(c.finish(tx, "t", &json!({"status":"completed"})).stop.is_none());
    })
}

#[test]
fn codex_web_search_items_normalize_actions_and_emit_compat_results() {
    let frames = codex_web_search_frames();
    let calls: Vec<_> = frames.iter().filter(|v| v["type"] == "tool_call").collect();
    let results: Vec<_> = frames.iter().filter(|v| v["type"] == "tool_result").collect();
    assert_eq!((calls.len(), results.len()), (3, 3));
    assert_eq!(calls[0]["tool"], "web_search");
    assert!(calls[0]["arguments"].is_null());
    assert_eq!(results[0]["arguments"]["action"], "openPage");
    assert_eq!(results[0]["result"]["ok"], true);
    assert_eq!(
        results[0]["result"]["summary"],
        "raw.example.com/org/repo/main/src/sync.rs"
    );
    assert_eq!(results[1]["arguments"]["pattern"], "on_key_down");
    assert_eq!(results[1]["result"]["summary"], "Found \"on_key_down\"");
    assert_eq!(results[2]["arguments"]["query"], "gpui android");
    assert_eq!(results[2]["arguments"]["queries"], json!(["gpui android", "gpui apk"]));
    assert_eq!(results[2]["result"]["summary"], "1 result");
}

#[test]
fn bound_mcp_wrapper_calls_are_classified_as_session_mcp() {
    let nacho_call = json!({
        "type": "tool_call",
        "name": "call_mcp_tool",
        "tool": "MCP Tool wait_thread",
        "arguments": {"ServerName": "nacho", "ToolName": "wait_thread", "Arguments": {"thread_id": "sub-1"}}
    });
    let nacho_resources = json!({
        "type": "tool_call",
        "name": "list_resources",
        "arguments": {"server_name": "nacho"}
    });
    let external_mcp = json!({
        "type": "tool_call",
        "name": "call_mcp_tool",
        "tool": "MCP Tool create_issue",
        "arguments": {"ServerName": "tracker", "ToolName": "create_issue"}
    });
    assert!(crate::replay::is_bound_tool(&nacho_call, "nacho"));
    assert!(crate::replay::is_bound_tool(&nacho_resources, "nacho"));
    assert!(!crate::replay::is_bound_tool(&external_mcp, "nacho"));
}

fn contexts(f: impl FnOnce(&Events)) -> Vec<(u64, Option<u64>)> {
    capture(f)
        .iter()
        .filter(|v| v["type"] == "context_updated")
        .map(|v| {
            (
                v["prompt_tokens"].as_u64().unwrap(),
                v["context_window"].as_u64(),
            )
        })
        .collect()
}

#[test]
fn acp_cost_and_repeated_usage_do_not_repeat_context() {
    let updates = contexts(|tx| {
        let mut events = AcpEvents::default();
        for mut update in [
            json!({"used":10}),
            json!({"size":100}),
            json!({"used":10}),
            json!({"cost":{"amount":0.5}}),
        ] {
            update["sessionUpdate"] = json!("usage_update");
            events.observe(
                tx,
                "s",
                &json!({"method":"session/update","params":{"sessionId":"s","update":update}}),
            );
        }
    });
    assert_eq!(updates, [(10, None), (10, Some(100))]);
}

#[test]
fn claude_full_message_does_not_repeat_stream_context() {
    let updates = contexts(|tx| {
        let mut events = ClaudeEvents::default();
        let message = json!({"id":"m","usage":{"input_tokens":5,"cache_read_input_tokens":7}});
        events.observe(
            tx,
            &json!({"type":"stream_event","event":{"type":"message_start","message":message}}),
        );
        events.observe(tx, &json!({"type":"assistant","message":message}));
        events.observe(
            tx,
            &json!({"type":"assistant","message":{"id":"n","usage":{"input_tokens":14}}}),
        );
    });
    assert_eq!(updates, [(12, None), (14, None)]);
}

#[test]
fn codex_reports_last_context_not_session_totals() {
    let updates = contexts(|tx| {
        let mut events = CodexEvents::default();
        for last in [
            json!({"totalTokens":12,"inputTokens":10}),
            json!({"totalTokens":12}),
            json!({"input_tokens":15}),
        ] {
            events.observe(
                tx,
                &json!({"method":"thread/tokenUsage/updated","params":{"tokenUsage":{
                "last":last,"total":{"totalTokens":400},"modelContextWindow":100}}}),
            );
        }
    });
    assert_eq!(updates, [(12, Some(100)), (15, Some(100))]);
}

#[test]
fn vibe_context_retains_window_across_sparse_stats() {
    use crate::vibe_events::{Projection, Session};
    let updates = contexts(|tx| {
        let mut session = Session::default();
        session.adopt(&json!({"session":{"id":"s","contextUsage":{"totalTokens":7}}}));
        let mut events = Projection::new(session, "t");
        let mut steering = crate::steering::Steering::detached(tx);
        for params in [
            json!({"contextWindow":100,"stats":{}}),
            json!({"stats":{"contextTokens":7}}),
            json!({"stats":{"contextTokens":12}}),
        ] {
            events.observe(
                tx,
                &json!({"method":"session/statsUpdated","params":params}),
                &mut steering,
            );
        }
    });
    assert_eq!(updates, [(7, Some(100)), (12, Some(100))]);
}
