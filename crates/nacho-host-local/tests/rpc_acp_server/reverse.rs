use super::*;
use nacho_contracts::{services, topics};
use nacho_kernel::Kernel;

struct PendingTurn(String);

impl PluginInstance for PendingTurn {
    fn describe(&self) -> Manifest {
        Manifest {
            id: self.0.clone(),
            version: "1".into(),
            provides: vec![services::LOOP.into()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::LOOP)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        _input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if method == "run_turn" {
                return Payload::json(&json!({"turn_id":47,"phase":{"phase":"pending_approval"}}));
            }
            Payload::json(&Value::Null)
        })
    }
}

async fn connected(forms: bool) -> TestResult<(Kernel, DuplexStream, StdioReader, Value)> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let id = kernel
        .providers_for_services(&[services::LOOP.into()])
        .pop()
        .ok_or("missing loop")?;
    kernel
        .reload_plugin(&id, Arc::new(PendingTurn(id.clone())), None)
        .await?;
    let (mut writer, input) = tokio::io::duplex(1 << 20);
    let (output, client) = tokio::io::duplex(1 << 20);
    tokio::spawn(serve_stdio_lines(input, output, kernel.clone(), rpc));
    let mut reader = BufReader::new(client).lines();
    let mut caps = json!({});
    if forms {
        caps["elicitation"] = json!({"form":{}});
        caps["session"] = json!({"notices":{}});
    }
    let init = request(
        1,
        "initialize",
        json!({"protocolVersion":1,"clientCapabilities":caps}),
    );
    stdio_call(&mut writer, &mut reader, init).await?;
    let session = create(&mut writer, &mut reader).await?;
    Ok((kernel, writer, reader, session))
}

async fn dialog(kernel: &Kernel, session: &Value, id: &str, kind: Value) -> TestResult<Value> {
    let action = if kind.is_null() { "status" } else { "create" };
    let req = json!({"session_id":session,"params":{"action":action,"request_id":id,
        "dialog":{"title":"Interactive test","kind":kind}}});
    Ok(kernel
        .call_service(services::DECISIONS, "external", Payload::json(&req)?)
        .await?
        .parse_json()?)
}

fn approval() -> Value {
    json!({"kind":"approval","actions":[
        {"id":"once","style":"secondary","label":"Allow Once","accepted":true},
        {"id":"always","style":"primary","label":"Allow Always","accepted":true},
        {"id":"deny","style":"secondary","label":"Decline","accepted":false}
    ]})
}

fn question() -> Value {
    let options = json!([{"id":"daily","label":"Daily"},{"id":"weekly","label":"Weekly"}]);
    json!({"kind":"questionnaire","steps":[
        {"id":"frequency","title":"Frequency","input":{"type":"single_choice","options":options}},
        {"id":"rates","title":"Rates","input":{"type":"multi_choice","options":options,"min":1,"max":2}},
        {"id":"notes","title":"Notes","input":{"type":"text","required":true}},
        {"id":"other","title":"Other","input":{"type":"single_choice","options":options,"allow_text":true}},
        {"id":"suggestion","title":"Suggestion","input":{"type":"single_choice","options":options,"allow_text":true}}
    ]})
}

async fn respond(
    reader: &mut StdioReader,
    writer: &mut DuplexStream,
    session: &Value,
) -> TestResult<()> {
    let frame = next_stdio_line(reader).await?;
    let p = &frame["params"];
    assert_eq!(&p["sessionId"], session, "{frame}");
    let result = if frame["method"] == "session/request_permission" {
        serde_json::from_value::<schema::RequestPermissionRequest>(p.clone())?;
        assert_eq!(p["options"][0]["kind"], "allow_always");
        assert_eq!(p["options"][1]["kind"], "allow_once");
        json!({"outcome":{"outcome":"selected","optionId":"always"}})
    } else {
        assert_eq!(frame["method"], "elicitation/create", "{frame}");
        serde_json::from_value::<schema::CreateElicitationRequest>(p.clone())?;
        assert_eq!(p["mode"], "form");
        assert_eq!(p["requestedSchema"]["properties"]["rates"]["type"], "array");
        let props = &p["requestedSchema"]["properties"];
        assert!(props["frequency"]["oneOf"].is_array());
        assert!(props["other"]["oneOf"].is_null());
        assert!(
            props["other"]["description"]
                .as_str()
                .is_some_and(|s| s.contains("Weekly"))
        );
        json!({"action":"accept","content":{
            "frequency":"daily","rates":["daily","weekly"],"notes":"one",
            "other":"Every summer","suggestion":"Weekly"
        }})
    };
    let response = json!({"jsonrpc":"2.0","id":frame["id"],"result":result});
    writer.write_all(format!("{response}\n").as_bytes()).await?;
    Ok(())
}

async fn resolved(kernel: &Kernel, session: &Value, id: &str) -> TestResult<Value> {
    tokio::time::timeout(TIMEOUT, async {
        loop {
            let answer = dialog(kernel, session, id, Value::Null).await?;
            if answer["status"] != "pending" {
                return Ok(answer);
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await?
}

async fn native_question(kernel: &Kernel, session: &Value) -> TestResult<Value> {
    let req = json!({"session_id":session,"tool_name":"ask_user",
        "invocation":{"turn_id":47,"call_id":"native","external":false},
        "arguments":{"title":"Interactive test","steps":question()["steps"]}});
    let response: Value = kernel
        .call_service(services::DECISIONS, "invoke_tool", Payload::json(&req)?)
        .await?
        .parse_json()?;
    let id = &response["pending"]["request_id"];
    assert!(id.is_string(), "{response}");
    Ok(id.clone())
}

async fn wait_question(kernel: &Kernel, id: &Value) -> TestResult<Value> {
    tokio::time::timeout(TIMEOUT, async {
        let get = json!({"id":id});
        loop {
            let response: Value = kernel
                .call_service(services::DECISIONS, "get", Payload::json(&get)?)
                .await?
                .parse_json()?;
            let status = &response["decision"]["status"];
            if status != "pending" {
                return Ok(status.clone());
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn v1_bound_questions_resume_on_decline_or_missing_form_capability() -> TestResult<()> {
    for (forms, status) in [(false, "cancelled"), (true, "rejected")] {
        let (kernel, mut writer, mut reader, session) = connected(forms).await?;
        let id = native_question(&kernel, &session).await?;
        writer
            .write_all(format!("{}\n", prompt(&session)).as_bytes())
            .await?;
        if forms {
            let form = next_stdio_line(&mut reader).await?;
            assert_eq!(form["method"], "elicitation/create");
            let decline = json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"decline"}});
            writer.write_all(format!("{decline}\n").as_bytes()).await?;
        }
        assert_eq!(wait_question(&kernel, &id).await?, status);
        let done = json!({"session_id":session,"turn_id":47,"answer":"ok"});
        kernel
            .emit(topics::AGENT_DONE, Payload::json(&done)?)
            .await?;
        let end = next_stdio_line(&mut reader).await?;
        assert_eq!(end["result"]["stopReason"], "end_turn", "{end}");
    }
    Ok(())
}

#[tokio::test]
async fn v1_reverse_requests_validate_and_resolve_real_permissions_and_forms() -> TestResult<()> {
    let (kernel, mut writer, mut reader, session) = connected(true).await?;
    dialog(&kernel, &session, "a", approval()).await?;
    dialog(&kernel, &session, "q", question()).await?;
    writer
        .write_all(format!("{}\n", prompt(&session)).as_bytes())
        .await?;
    respond(&mut reader, &mut writer, &session).await?;
    respond(&mut reader, &mut writer, &session).await?;
    drop(writer);
    let a = resolved(&kernel, &session, "a").await?;
    assert_eq!(a["action_id"], "always");
    let q = resolved(&kernel, &session, "q").await?;
    assert_eq!(q["answers"][0]["selected"], json!(["daily"]));
    assert_eq!(q["answers"][1]["selected"], json!(["daily", "weekly"]));
    assert_eq!(q["answers"][2]["text"], "one");
    assert_eq!(q["answers"][3]["text"], "Every summer");
    assert_eq!(q["answers"][4]["selected"], json!(["weekly"]));
    let done = json!({"session_id":session,"turn_id":47,"answer":"ok"});
    kernel
        .emit(topics::AGENT_DONE, Payload::json(&done)?)
        .await?;
    let end = next_stdio_line(&mut reader).await?;
    assert_eq!(end["result"]["stopReason"], "end_turn", "{end}");
    Ok(())
}

#[tokio::test]
async fn v1_input_eof_retires_an_unanswerable_reverse_request() -> TestResult<()> {
    let (kernel, mut writer, mut reader, session) = connected(true).await?;
    dialog(&kernel, &session, "question", question()).await?;
    writer
        .write_all(format!("{}\n", prompt(&session)).as_bytes())
        .await?;
    let form = next_stdio_line(&mut reader).await?;
    assert_eq!(form["method"], "elicitation/create");
    drop(writer);
    let withdrawn = next_stdio_line(&mut reader).await?;
    assert_eq!(withdrawn["method"], "$/cancel_request", "{withdrawn}");
    assert_eq!(withdrawn["params"]["requestId"], form["id"]);
    let end = next_stdio_line(&mut reader).await?;
    assert_eq!(end["result"]["stopReason"], "cancelled", "{end}");
    let remaining = tokio::time::timeout(TIMEOUT, reader.next_line()).await??;
    assert!(remaining.is_none());
    Ok(())
}

#[tokio::test]
async fn v1_cancel_retires_pending_requests_and_skips_unadvertised_forms() -> TestResult<()> {
    let (kernel, mut writer, mut reader, session) = connected(false).await?;
    dialog(&kernel, &session, "q", question()).await?;
    dialog(&kernel, &session, "a", approval()).await?;
    writer
        .write_all(format!("{}\n", prompt(&session)).as_bytes())
        .await?;
    let frame = next_stdio_line(&mut reader).await?;
    assert_eq!(frame["method"], "session/request_permission", "{frame}");
    assert_eq!(
        resolved(&kernel, &session, "q").await?["status"],
        "cancelled"
    );
    let cancel = json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}});
    writer.write_all(format!("{cancel}\n").as_bytes()).await?;
    let withdrawn = next_stdio_line(&mut reader).await?;
    assert_eq!(withdrawn["method"], "$/cancel_request", "{withdrawn}");
    assert_eq!(withdrawn["params"]["requestId"], frame["id"]);
    let end = next_stdio_line(&mut reader).await?;
    assert_eq!(end["result"]["stopReason"], "cancelled");
    Ok(())
}

#[tokio::test]
async fn v1_load_reconciles_revised_messages_and_gates_rich_updates() -> TestResult<()> {
    for enabled in [true, false] {
        let (kernel, mut writer, mut reader, session) = connected(enabled).await?;
        for (kind, payload) in [
            (
                "assistant_message",
                json!({"segment_id":"a","operation_id":"x","content":"old"}),
            ),
            (
                "agent_activity",
                json!({"kind":"segment_revision","operation_id":"x","data":{"segment_id":"a","text":"corrected"}}),
            ),
            (
                "agent_activity",
                json!({"kind":"plan","data":{"plan":[{"step":"Review","status":"inProgress"}]}}),
            ),
            (
                "agent_activity",
                json!({"kind":"notice","data":{"message":"heads up","severity":"warning"}}),
            ),
            (
                "tool_call",
                json!({"tool":"generate","call_id":"c","arguments":{"path":"image.png"}}),
            ),
            (
                "tool_result",
                json!({"call_id":"c","content":[{"type":"image","mimeType":"image/png","data":"QUJD"}],"ok":true}),
            ),
            (
                "context_updated",
                json!({"prompt_tokens":150,"context_window":10000}),
            ),
        ] {
            let data = json!({"session_id":session,"kind":kind,"payload":payload});
            kernel
                .call_service(services::SESSION, "append_event", Payload::json(&data)?)
                .await?;
        }
        let load = request(
            4,
            "session/load",
            json!({"sessionId":session,"cwd":"/tmp","mcpServers":[]}),
        );
        let (_, history) = exchange(&mut writer, &mut reader, load).await?;
        assert_eq!(history[0]["content"]["text"], "corrected");
        assert_eq!(history[1]["entries"][0]["status"], "in_progress");
        assert_eq!(
            history.iter().any(|u| u["sessionUpdate"] == "notice"),
            enabled
        );
        assert!(
            history
                .iter()
                .any(|u| u["content"][0]["content"]["data"] == "QUJD")
        );
        assert_eq!(history.last().ok_or("no updates")?["used"], 150);
        assert!(!serde_json::to_string(&history)?.contains("old"));
    }
    Ok(())
}

#[tokio::test]
async fn v1_live_draft_streams_before_commit_and_only_emits_the_missing_suffix() -> TestResult<()> {
    let (kernel, mut writer, mut reader, session) = connected(true).await?;
    dialog(&kernel, &session, "ready", approval()).await?;
    writer
        .write_all(format!("{}\n", prompt(&session)).as_bytes())
        .await?;
    respond(&mut reader, &mut writer, &session).await?;
    resolved(&kernel, &session, "ready").await?;
    for data in [
        json!({"session_id":"foreign","delta":"not this session"}),
        json!({"session_id":session,"delta":"start"}),
        json!({"session_id":session,"text":"start","delta":"start"}),
        json!({"session_id":session,"text":"start here","delta":" here"}),
    ] {
        kernel
            .emit(topics::AGENT_DELTA, Payload::json(&data)?)
            .await?;
    }
    let first = next_stdio_line(&mut reader).await?;
    let second = next_stdio_line(&mut reader).await?;
    let a = &first["params"]["update"];
    assert_eq!(a["content"]["text"], "start");
    assert_eq!(second["params"]["update"]["content"]["text"], " here");
    assert_eq!(a["messageId"], second["params"]["update"]["messageId"]);
    let data = json!({"session_id":session,"kind":"assistant_message","payload":{"role":"assistant","content":"start here!"}});
    kernel
        .call_service(services::SESSION, "append_event", Payload::json(&data)?)
        .await?;
    let last = next_stdio_line(&mut reader).await?;
    assert_eq!(last["params"]["update"]["content"]["text"], "!");
    assert_eq!(last["params"]["update"]["messageId"], a["messageId"]);
    let done = json!({"session_id":session,"turn_id":47,"answer":"start here!"});
    kernel
        .emit(topics::AGENT_DONE, Payload::json(&done)?)
        .await?;
    let end = next_stdio_line(&mut reader).await?;
    assert_eq!(end["result"]["stopReason"], "end_turn", "{end}");
    Ok(())
}

#[tokio::test]
async fn declining_a_form_retires_only_that_callback_and_does_not_stop_the_prompt() -> TestResult<()>
{
    let (kernel, mut writer, mut reader, session) = connected(true).await?;
    dialog(&kernel, &session, "q", question()).await?;
    writer
        .write_all(format!("{}\n", prompt(&session)).as_bytes())
        .await?;
    let form = next_stdio_line(&mut reader).await?;
    assert_eq!(form["method"], "elicitation/create");
    let decline = json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"decline"}});
    writer
        .write_all(format!("{decline}\n{decline}\n").as_bytes())
        .await?;
    assert_eq!(
        resolved(&kernel, &session, "q").await?["status"],
        "rejected"
    );
    dialog(&kernel, &session, "follow", approval()).await?;
    respond(&mut reader, &mut writer, &session).await?;
    assert_eq!(
        resolved(&kernel, &session, "follow").await?["action_id"],
        "always"
    );
    let done = json!({"session_id":session,"turn_id":47,"answer":"ok"});
    kernel
        .emit(topics::AGENT_DONE, Payload::json(&done)?)
        .await?;
    let end = next_stdio_line(&mut reader).await?;
    assert_eq!(end["result"]["stopReason"], "end_turn", "{end}");
    Ok(())
}

#[tokio::test]
async fn v1_suspended_turn_rechecks_a_terminal_checkpoint_even_without_another_notice()
-> TestResult<()> {
    let (kernel, mut writer, mut reader, session) = connected(true).await?;
    let cp = json!({"session_id":session,"checkpoint":{
        "session_id":session,"turn_id":47,"phase":{"phase":"completed"},"stop":{"reason":"max_tokens"}
    }});
    kernel
        .call_service(services::SESSION, "save_checkpoint", Payload::json(&cp)?)
        .await?;
    let (end, _) = stdio_call(&mut writer, &mut reader, prompt(&session)).await?;
    assert_eq!(end["result"]["stopReason"], "max_tokens", "{end}");
    Ok(())
}

#[tokio::test]
async fn v1_suspended_turn_honors_matching_cancelled_without_done() -> TestResult<()> {
    let (kernel, mut writer, mut reader, session) = connected(true).await?;
    dialog(&kernel, &session, "a", approval()).await?;
    writer
        .write_all(format!("{}\n", prompt(&session)).as_bytes())
        .await?;
    let frame = next_stdio_line(&mut reader).await?;
    assert_eq!(frame["method"], "session/request_permission", "{frame}");
    for (sid, id) in [(session.clone(), 46), (json!("unrelated"), 47)] {
        kernel
            .emit(
                topics::AGENT_DONE,
                Payload::json(&json!({"session_id":sid,"turn_id":id,"answer":"unrelated"}))?,
            )
            .await?;
    }
    let msg = json!({"session_id":session,"turn_id":47});
    kernel
        .emit(topics::AGENT_CANCELLED, Payload::json(&msg)?)
        .await?;
    let withdrawn = next_stdio_line(&mut reader).await?;
    assert_eq!(withdrawn["method"], "$/cancel_request", "{withdrawn}");
    assert_eq!(withdrawn["params"]["requestId"], frame["id"]);
    let end = next_stdio_line(&mut reader).await?;
    assert_eq!(end["result"]["stopReason"], "cancelled", "{end}");
    Ok(())
}
