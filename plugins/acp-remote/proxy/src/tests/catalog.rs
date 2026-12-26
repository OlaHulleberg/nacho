use nacho_contracts::llm::PermissionMode;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::acp_events::AcpEvents;
use crate::claude_events::ClaudeEvents;
use crate::codex_events::CodexEvents;
use crate::steering::Steering;
use crate::turn::Events;
use crate::vibe_events::{Projection, Session};

fn tags(provider: &str, family: &str) -> Vec<String> {
    let catalog: Value = serde_json::from_str(include_str!("wire-tags.json")).unwrap();
    let tags: Vec<String> = serde_json::from_value(catalog[provider][family].clone()).unwrap();
    assert!(!tags.is_empty());
    tags
}

fn classified(f: impl FnOnce(&Events)) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    f(&tx);
    while let Ok(frame) = rx.try_recv() {
        assert_ne!(
            frame["kind"], "unhandled",
            "missing wire classification: {frame}"
        );
    }
}

#[test]
fn acp_v1_and_both_translated_update_sets_are_classified() {
    let all = tags("ACP", "v1 update");
    for name in ["OpenCode", "Vibe ACP"] {
        for tag in tags(name, "ACP update") {
            assert!(all.contains(&tag), "{name}: {tag}");
        }
    }
    classified(|tx| {
        for tag in all {
            let u = json!({"sessionUpdate":tag,"messageId":"m","content":{"text":"test"},"toolCallId":"c"});
            let frame = json!({"method":"session/update","params":{"sessionId":"s","update":u}});
            AcpEvents::default().observe(tx, "s", &frame);
        }
        for tag in tags("Vibe ACP", "Extension notification")
            .into_iter()
            .chain(tags("ACP", "v1 both"))
        {
            AcpEvents::default().observe(tx, "s", &json!({"method":tag}));
        }
        for reason in tags("ACP", "v1 stopReason") {
            let done = json!({"result":{"stopReason":reason}});
            let reply = AcpEvents::default().finish(tx, "s", &done);
            if reason == "end_turn" {
                assert!(reply.stop.is_none());
            } else {
                assert_eq!(reply.stop.unwrap().reason, reason);
            }
        }
    });
}

#[test]
fn acp_and_codex_reverse_methods_use_distinct_reply_families() {
    for name in tags("ACP", "v1 to client") {
        match name.as_str() {
            "session/update" | "elicitation/complete" | "auth/status_update" => classified(|tx| {
                let p = json!({"update":{"sessionUpdate":"notice"}});
                AcpEvents::default().observe(tx, "s", &json!({"method":name,"params":p}));
            }),
            "session/request_permission" | "elicitation/create" => {}
            name if name.starts_with("fs/") || name.starts_with("terminal/") => {
                let r = crate::acp_stdio::build_agent_request_reply(
                    &json!(1),
                    name,
                    None,
                    PermissionMode::Auto,
                    false,
                );
                assert_eq!(r["error"]["code"], -32601);
            }
            _ => panic!("new ACP request {name}"),
        }
    }
    for name in tags("Codex", "ServerRequest") {
        let request = json!({"method":name,"id":"r","params":{}});
        let r = crate::thread_rpc::server_reply(&request, PermissionMode::Auto, false);
        assert_eq!(r["id"], "r");
        match name.as_str() {
            "account/chatgptAuthTokens/refresh" | "attestation/generate" => {
                assert_eq!(r["error"]["code"], -32601)
            }
            "item/tool/requestUserInput" => assert!(r["result"]["answers"].is_object()),
            "mcpServer/elicitation/request" => assert_eq!(r["result"]["action"], "cancel"),
            "item/permissions/requestApproval" => assert!(r["result"]["permissions"].is_object()),
            "item/tool/call" => assert_eq!(r["result"]["success"], false),
            "execCommandApproval" | "applyPatchApproval" => {
                assert_eq!(r["result"]["decision"], "approved")
            }
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
                assert_eq!(r["result"]["decision"], "accept")
            }
            _ => panic!("new server request {name}"),
        }
    }
}

#[test]
fn codex_notifications_and_items_are_classified() {
    classified(|tx| {
        for method in tags("Codex", "ServerNotification") {
            let params = json!({"item":{"type":"userMessage"},"itemId":"i"});
            let frame = json!({"method":method,"params":params});
            assert_eq!(
                CodexEvents::default().observe(tx, &frame),
                method == "turn/completed"
            );
        }
        for kind in tags("Codex", "ThreadItem") {
            let p = json!({"item":{"id":"i","type":kind}});
            let frame = json!({"method":"item/completed","params":p});
            assert!(!CodexEvents::default().observe(tx, &frame));
        }
    });
}

#[test]
fn claude_messages_blocks_and_deltas_are_classified() {
    let sdk = "Claude Code";
    classified(|tx| {
        let mut events = ClaudeEvents::default();
        for name in tags(sdk, "SDKMessage")
            .into_iter()
            .chain(tags(sdk, "Other envelopes"))
        {
            let v = match name.as_str() {
                "user (isReplay)" => json!({"type":"user","isReplay":true}),
                "control_request" => continue,
                n if n.starts_with("system/") => json!({"type":"system","subtype":&n[7..]}),
                _ => json!({"type":name}),
            };
            events.observe(tx, &v);
        }
        for tag in tags(sdk, "BetaRawMessageStreamEvent") {
            let event =
                json!({"type":tag,"content_block":{"type":"text"},"delta":{"type":"text_delta"}});
            events.observe(tx, &json!({"type":"stream_event","event":event}));
        }
        for tag in tags(sdk, "BetaRawContentBlockDelta") {
            let event = json!({"type":"content_block_delta","delta":{"type":tag}});
            events.observe(tx, &json!({"type":"stream_event","event":event}));
        }
        for tag in tags(sdk, "BetaContentBlock") {
            let b = json!({"type":tag,"id":"use","tool_use_id":"call"});
            events.observe(tx, &json!({"type":"assistant","message":{"content":[b]}}));
        }
    });
}

#[test]
fn claude_errors_and_result_subtypes_are_not_success() {
    classified(|tx| {
        for name in tags("Claude Code", "assistant.error") {
            let mut events = ClaudeEvents::default();
            events.observe(tx, &json!({"type":"assistant","error":name}));
            let reply = events
                .observe(tx, &json!({"type":"result","is_error":true}))
                .unwrap();
            assert!(reply.stop.is_some(), "{name}");
        }
        for name in tags("Claude Code", "result.subtype") {
            let v = json!({"type":"result","subtype":name});
            let r = ClaudeEvents::default().observe(tx, &v).unwrap();
            assert_eq!(r.stop.is_none(), name == "success", "{name}");
        }
    });
}

#[test]
fn vibe_projections_notices_side_channels_and_history_are_classified() {
    let app = "Vibe app-server";
    classified(|tx| {
        let mut steering = Steering::detached(tx);
        let mut session = Session::default();
        session.adopt(&json!({"session":{"id":"s"},"eventId":0}));
        let mut events = Projection::new(session, "t");
        for family in [
            "Sequenced projection",
            "Non-projection notice",
            "Additional channels",
        ] {
            for name in tags(app, family) {
                let p = json!({"sessionId":"s","turnId":"t","turn":{"id":"t"},"patch":[]});
                events.observe(tx, &json!({"method":name,"params":p}), &mut steering);
            }
        }
        for kind in tags(app, "PublicHistoryEntry") {
            let entry = json!({"id":kind,"type":kind,"turnId":"t"});
            let frame = json!({"method":"history/entryAdded","params":{"entry":entry}});
            events.observe(tx, &frame, &mut steering);
        }
    });
}

#[test]
fn vibe_effect_states_and_patch_operations_keep_their_meanings() {
    for status in tags("Vibe app-server", "EffectState") {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut events = Projection::new(Session::default(), "t");
        let entry = json!({"id":"e","type":"effect","turnId":"t","state":{"status":status}});
        let frame = json!({"method":"history/entryAdded","params":{"entry":entry}});
        events.observe(&tx, &frame, &mut Steering::detached(&tx));
        assert_eq!(rx.try_recv().unwrap()["type"], "tool_call");
        let running = matches!(status.as_str(), "running" | "pending" | "blocked");
        assert_eq!(rx.try_recv().is_err(), running, "{status}");
    }
    for op in tags("Vibe app-server", "JsonPatchOperation") {
        let patch = json!([{"op":op,"path":"/t","value":"a"}]);
        let result = crate::vibe_patch::apply(&json!({"t":"a"}), &patch).unwrap();
        match op.as_str() {
            "append" => assert_eq!(result["t"], "aa"),
            "remove" => assert_eq!(result, json!({})),
            "add" | "test" | "replace" => assert_eq!(result["t"], "a"),
            _ => panic!("new operation {op}"),
        }
    }
}

#[test]
fn codex_mcp_approval_is_distinct_from_a_question_and_uses_offered_persistence() {
    let mut p = json!({"mode":"form","_meta":{"codex_approval_kind":"mcp_tool_call",
        "persist":["session","always"]},"requestedSchema":{"type":"object","properties":{}}});
    let automatic = |p: &Value| crate::requests::automatic_elicitation(p, true);
    let request = json!({"id":5,"method":"mcpServer/elicitation/request","params":p});
    let once = json!({"status":"resolved","action_id":"once"});
    let reply = crate::requests::codex_answer(&request, &once);
    assert_eq!(
        reply["result"],
        json!({"action":"accept","content":null,"_meta":null})
    );
    assert_eq!(automatic(&p)["_meta"]["persist"], "always");
    p["_meta"]["persist"] = json!("session");
    assert_eq!(automatic(&p)["_meta"]["persist"], "session");
    p["_meta"]["persist"] = json!([]);
    assert!(automatic(&p)["_meta"].is_null());
    p["requestedSchema"]["properties"] = json!({"answer":{"type":"string"}});
    assert_ne!(automatic(&p)["action"], "accept");
}

#[test]
fn vibe_approvals_use_actual_scopes_and_respect_explicit_choices() {
    let mut cb = json!({"callbackId":"id", "detail":{"kind":"approval","choices":[
        "cancel_turn","approve","deny","approve_for_session","approve_permanently"],
        "grantScopes":{"approve_for_session":[{"kind":"exact_call","subject":"example"}]}}});
    let ids = |cb: &Value| {
        let dialog = crate::requests::vibe_approval("OK?", &cb["detail"]).unwrap();
        dialog["kind"]["actions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].clone())
            .collect::<Vec<_>>()
    };
    let reply = |cb: &Value, id: &str| {
        let answer = json!({"action_id":id});
        crate::requests::vibe_answer(cb, &answer)["output"]["decision"].clone()
    };
    assert_eq!(ids(&cb), ["always", "once", "session", "deny", "cancel"]);
    assert_eq!(reply(&cb, "always"), json!({"type":"approve_permanently"}));
    assert_eq!(reply(&cb, "session"), json!({"type":"approve_for_session"}));
    assert_eq!(reply(&cb, "once"), json!({"type":"approve"}));
    assert_eq!(reply(&cb, "cancel"), json!({"type":"cancel_turn"}));
    cb["detail"]["choices"] = json!(["approve", "approve_for_session", "deny"]);
    assert_eq!(ids(&cb), ["always", "once", "deny"]);
    assert_eq!(reply(&cb, "always"), json!({"type":"approve_for_session"}));
    cb["detail"]["choices"] = json!(["approve", "cancel_turn"]);
    cb["detail"]["outsideDefaultScope"] = json!(true);
    assert_eq!(ids(&cb), ["once", "cancel"]);
    assert_eq!(
        reply(&cb, "once"),
        json!({"type":"approve","allowOutsideDefaultScope":true})
    );
    assert_eq!(reply(&cb, "cancel"), json!({"type":"cancel_turn"}));
}

#[test]
fn optional_form_fields_do_not_overwrite_a_selection() {
    let mut result = json!({"status":"resolved","answers":[
        {"step_id":"q0","text":"","selected":["First"]},
        {"step_id":"other:q0","text":"  "},{"step_id":"q0_custom","text":""}]});
    let schema = json!({"requestedSchema":{"properties":{
        "q0":{"type":"string","oneOf":[{"const":"First","description":"One"}]},
        "q0_custom":{"type":"string"}}}});
    let dialog = crate::forms::form(&schema);
    let steps = &dialog["kind"]["steps"];
    assert_eq!(steps[0]["input"]["options"][0]["description"], "One");
    assert_eq!(
        crate::forms::form_result(&schema, &result)["content"],
        json!({"q0":"First"})
    );
    let cb = json!({"callbackId":"q","detail":{"kind":"user_input","request":{"questions":[{"question":"Which?"}]}}});
    let answer =
        |r: &Value| crate::requests::vibe_answer(&cb, r)["output"]["result"]["answers"][0].clone();
    assert_eq!(
        answer(&result),
        json!({"answer":"First","question":"Which?","isOther":false})
    );
    result["answers"][1]["text"] = json!("Different");
    assert_eq!(
        answer(&result),
        json!({"answer":"Different","question":"Which?","isOther":true})
    );
}

#[test]
fn codex_permission_profiles_keep_auto_mode_independent_of_builtin_tools() {
    let network = json!({"enabled":true});
    let request = json!({"id":9,"method":"item/permissions/requestApproval",
        "params":{"permissions":{"network":network,"fileSystem":null}}});
    let reply = crate::thread_rpc::server_reply(&request, PermissionMode::Auto, true);
    assert_eq!(
        reply["result"],
        json!({"scope":"turn","permissions":{"network":network}})
    );
    let answer =
        crate::requests::codex_answer(&request, &json!({"action_id":"always","status":"resolved"}));
    assert_eq!(
        answer["result"],
        json!({"scope":"session","permissions":{"network":network}})
    );
}

#[test]
fn speed_catalog_uses_native_tiers_then_legacy_fallback() {
    let page = json!({"data":[
        {"model":"a","defaultServiceTier":"priority","additionalSpeedTiers":["fast"],
         "serviceTiers":[{"id":"priority","name":"Fast","description":"more usage"},
                         {"id":"priority"},{"id":"turbo","name":"Turbo"}]},
        {"model":"b","serviceTiers":[],"additionalSpeedTiers":["fast"]},
        {"model":"c","serviceTiers":[{},{"id":"default"}]}
    ]});
    let mut models = Vec::new();
    crate::models::append_jsonrpc_model_list_page(&page, &mut Default::default(), &mut models);
    let tiers = &models[0].service_tiers;
    assert_eq!(tiers.len(), 3);
    assert_eq!(tiers[0].id, "default");
    assert!(!tiers[0].is_default);
    assert!(tiers[1].is_default);
    assert_eq!(tiers[1].id, "priority");
    assert_eq!(tiers[1].description, "more usage");
    assert_eq!(tiers[2].label, "Turbo");
    assert!(models[1].service_tiers[0].is_default);
    assert_eq!(models[1].service_tiers[1].id, "fast");
    assert!(models[2].service_tiers.is_empty());
}

#[test]
fn control_speed_is_opt_in_and_reports_fallback() {
    let init = json!({"response":{"response":{"models":[
        {"value":"a","supportsFastMode":true},
        {"value":"b","supportsFastMode":false},
        {"value":"c"}
    ]}}});
    let catalog = crate::models::parse_control_initialize_catalog(&init);
    assert_eq!(catalog.models[0].service_tiers[1].id, "fast");
    assert!(
        catalog.models[1..]
            .iter()
            .all(|m| m.service_tiers.is_empty())
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    crate::speed::report_control_fallback(&tx, &json!({"type":"result","fast_mode_state":"on"}));
    assert!(rx.try_recv().is_err());
    crate::speed::report_control_fallback(
        &tx,
        &json!({
            "type":"result","fast_mode_state":"off","fast_mode_disabled_reason":"extra_usage_disabled"
        }),
    );
    assert!(rx.try_recv().unwrap().to_string().contains("credits"));
}
