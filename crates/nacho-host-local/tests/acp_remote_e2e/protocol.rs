use super::*;

const AGENT: &str = r#"
import json,sys,time
def send(**v): print(json.dumps(dict(jsonrpc="2.0",**v)),flush=True)
def update(tag,**data):
    send(method="session/update",params=dict(sessionId="s",update=dict(sessionUpdate=tag,**data)))
def text(value): update("agent_message_chunk",content=dict(type="text",text=value))
for line in sys.stdin:
    f=json.loads(line)
    m=f.get("method")
    if m=="session/prompt":
        active=f["id"]
        send(method="session/update",params=dict(sessionId="other",update=dict(sessionUpdate="agent_message_chunk",content=dict(type="text",text="foreign"))))
        text("Before the tool")
        update("tool_call",toolCallId="call",title="Edit",kind="edit",status="pending")
        opts=[dict(kind="allow_once",optionId="temporary",name="Once"),dict(kind="allow_always",optionId="remember",name="Always")]
        send(id="card",method="session/request_permission",params=dict(sessionId="s",toolCall=dict(toolCallId="call",kind="edit",title="Edit"),options=opts))
    elif m=="session/cancel":
        time.sleep(.35)
        text("While stopping")
        send(id=active,result=dict(stopReason="cancelled"))
        break
    elif f.get("id")=="card":
        selected=f["result"]["outcome"].get("optionId")
        if not selected:continue
        update("tool_call_update",toolCallId="call",status="in_progress",rawInput={"choice":selected})
        update("tool_call_update",toolCallId="call",status="failed",content=[dict(type="content",content=dict(type="text",text="no change"))])
        text(selected)
        update("usage_update",used=30,size=70,cost=dict(currency="USD",amount=.1))
        send(id=active,result=dict(stopReason="max_tokens"))
        break
    elif m=="initialize":send(id=f["id"],result=dict(protocolVersion=1))
    elif "id" in f:send(id=f["id"],result=dict(sessionId="s"))
"#;

async fn setup_agent(addr: SocketAddr) -> TestResult<Kernel> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    let base = spawn_router(build_router_with_token(kernel.clone(), rpc, None)).await?;
    let mut cli = pr4_test_harness("");
    cli.id = "wire-peer".into();
    cli.command = "python3".into();
    cli.protocol = AcpProtocol::AcpStdio;
    cli.update = None;
    cli.launch.base_args = vec!["-u".into(), "-c".into(), AGENT.into()];
    let cfg = AcpRemoteConfig {
        active_host_id: "http".into(),
        idle_timeout_secs: 300,
        mcp_public_base_url: Some(format!("http://localhost:{}", base.port())),
        static_http: AcpStaticEndpointConfig {
            endpoint_url: format!("http://localhost:{}", addr.port()),
            bearer_token: "fixture".into(),
            extra_headers: BTreeMap::new(),
        },
        custom_harnesses: vec![cli],
        ..Default::default()
    };
    let _: Value = call_json(&kernel, services::ACP_REMOTE, "set_config", &cfg).await?;
    kv_put(&kernel, "thread_titles", "settings", json!({"mode":"off"})).await?;
    Ok(kernel)
}

async fn decide(kernel: &Kernel, choice: &str) -> TestResult<()> {
    let request = json!({"session_id":choice});
    loop {
        let list: Value = call_json(kernel, services::DECISIONS, "list", &request).await?;
        if let Some(decision) = list["decisions"].as_array().and_then(|items| items.first()) {
            let actions = &decision["request"]["kind"]["actions"];
            assert_eq!(actions[0]["label"], "Allow Always");
            assert_eq!(actions[0]["style"], "primary");
            assert_eq!(actions[1]["label"], "Allow Once");
            if choice == "cancel" {
                let _: Value = call_json(kernel, services::LOOP, "cancel_turn", &request).await?;
            } else {
                let reply = json!({"request_id":decision["id"],"action_id":choice});
                let _: Value = call_json(kernel, services::DECISIONS, "resolve", &reply).await?;
            }
            return Ok(());
        }
        sleep(Duration::from_millis(25)).await;
    }
}

async fn exercise_choice(kernel: &Kernel, choice: &str, expected: &str) -> TestResult<()> {
    let _: SessionMeta = call_json(
        kernel,
        services::SESSION,
        "create_session",
        &json!({"id":choice,"title":choice}),
    )
    .await?;
    let req = json!({"session_id":choice,"prompt":"check","model_config":{
        "provider":"acp:wire-peer","model":"wire-peer","permission_mode":"supervised"}});
    let turn = call_json::<_, TurnRes>(kernel, services::LOOP, "run_turn", &req);
    let (result, ()) = tokio::try_join!(turn, decide(kernel, choice))?;
    let reason = if choice == "cancel" {
        "cancelled"
    } else {
        "max_tokens"
    };
    assert_eq!(
        result.stop.as_ref().map(|s| s.reason.as_str()),
        Some(reason),
        "{result:?}"
    );
    verify_history(kernel, choice, expected, reason).await
}

async fn verify_history(
    kernel: &Kernel,
    choice: &str,
    expected: &str,
    reason: &str,
) -> TestResult<()> {
    let req = json!({"session_id":choice});
    let history: GetEventsRes = call_json(kernel, services::SESSION, "get_events", &req).await?;
    let all = &history.events;
    let entries = |kind: &str| {
        all.iter()
            .filter(|e| e.kind == kind)
            .map(|e| &e.payload)
            .collect::<Vec<_>>()
    };
    let messages = entries("assistant_message");
    assert_eq!(messages.len(), 2, "{all:?}");
    assert_eq!(messages[0]["content"], "Before the tool");
    assert_eq!(messages[1]["content"], expected);
    assert_eq!(messages[1]["stop"]["reason"], reason);
    assert_eq!(entries("tool_call").len(), 1);
    assert_eq!(entries("tool_result").len(), 1);
    if choice == "cancel" {
        assert_eq!(entries("cancelled").len(), 1);
    } else {
        assert_eq!(entries("tool_update").len(), 1);
        assert_eq!(entries("tool_result")[0]["ok"], false);
        assert_eq!(entries("error").len(), 1);
    }
    assert_eq!(count_mcp_tokens(kernel).await?, 0);
    Ok(())
}

async fn exercise(dir: &Path) -> TestResult<()> {
    let addr = TcpListener::bind("127.0.0.1:0").await?.local_addr()?;
    let mut proxy = start_proxy(dir, addr).await?;
    let kernel = setup_agent(addr).await?;
    for (choice, text) in [
        ("always", "remember"),
        ("once", "temporary"),
        ("cancel", "While stopping"),
    ] {
        exercise_choice(&kernel, choice, text).await?;
    }
    proxy.kill().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "set NACHO_TEST_PROXY to the compiled proxy binary"]
async fn live_proxy_decisions_revisions_and_local_stop_reach_the_session_log_once() -> TestResult<()>
{
    let dir = pr4_temp_db_path();
    std::fs::create_dir(&dir)?;
    let result = timeout(Duration::from_secs(45), exercise(&dir)).await;
    std::fs::remove_dir_all(&dir)?;
    result?
}
