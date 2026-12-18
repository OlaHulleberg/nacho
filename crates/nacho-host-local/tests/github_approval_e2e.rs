#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::error::Error;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use nacho_contracts::agent::{LoopCheckpoint, LoopPhase, RunTurnReq};
use nacho_contracts::llm::{ChatMessage, ModelConfig, ToolCall};
use nacho_contracts::services;
use nacho_contracts::session::{CheckpointSaveReq, CreateSessionReq, GetEventsReq, GetEventsRes};
use nacho_contracts::storage::{KvGetReq, KvPutReq};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ToolInvocation};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use nacho_host_local::{boot_full_kernel, boot_full_kernel_with_options, build_router_with_token};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

#[derive(Default)]
struct GithubState {
    account: Mutex<Value>,
    mutations: Mutex<Vec<String>>,
    issue_number: Mutex<u64>,
    remote_branch: Mutex<Option<(String, String)>>,
}

async fn spawn_github() -> Result<(SocketAddr, Arc<GithubState>), Box<dyn Error>> {
    let state = Arc::new(GithubState::default());
    *state.account.lock().unwrap() = json!({
        "connected":true,"account":"octocat","credential_generation":1,
        "policy_revision":0,"policy":"full_access"
    });
    let app = Router::new()
        .route("/ui/integrations/github", get(account).post(integration))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((addr, state))
}

async fn account(State(state): State<Arc<GithubState>>) -> Json<Value> {
    Json(state.account.lock().unwrap().clone())
}

async fn integration(
    State(state): State<Arc<GithubState>>,
    Json(input): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let payload = &input["payload"];
    assert_eq!(input["integration"], "github");
    {
        let mut account = state.account.lock().unwrap();
        if payload["expected_generation"] != account["credential_generation"]
            || payload["expected_policy_revision"] != account["policy_revision"]
        {
            return (StatusCode::CONFLICT, Json(json!({"error":"conflict"})));
        }
        if input["action"] == "set-policy" {
            account["policy"] = payload["policy"].clone();
            account["policy_revision"] = json!(account["policy_revision"].as_u64().unwrap() + 1);
            return (StatusCode::OK, Json(account.clone()));
        }
    }
    assert_eq!(input["action"], "api-request");
    let path = payload["relative_path"].as_str().unwrap();
    let (status, Json(body)) = match (payload["method"].as_str(), path) {
        (Some("GET"), "/repos/octocat/demo") => (StatusCode::OK, repo().await),
        (Some("POST"), "/repos/octocat/demo/issues") => create_issue(State(state)).await,
        (Some("GET"), path) => {
            let branch = path
                .strip_prefix("/repos/octocat/demo/git/ref/heads/")
                .unwrap();
            branch_ref(State(state), Path(branch.to_owned())).await
        }
        _ => panic!("unexpected GitHub request {input}"),
    };
    (
        StatusCode::OK,
        Json(json!({"status":status.as_u16(),"body":body.to_string()})),
    )
}

async fn repo() -> Json<Value> {
    Json(json!({"permissions": {"push": true, "triage": true}}))
}

async fn branch_ref(
    State(state): State<Arc<GithubState>>,
    Path(branch): Path<String>,
) -> (StatusCode, Json<Value>) {
    let remote = state.remote_branch.lock().unwrap().clone();
    match remote {
        Some((name, sha)) if name == branch => {
            (StatusCode::OK, Json(json!({"object": {"sha": sha}})))
        }
        _ => (
            StatusCode::NOT_FOUND,
            Json(json!({"message": "Not Found"})),
        ),
    }
}

async fn create_issue(State(state): State<Arc<GithubState>>) -> (StatusCode, Json<Value>) {
    state
        .mutations
        .lock()
        .unwrap()
        .push("POST issue".to_owned());
    let mut number = state.issue_number.lock().unwrap();
    *number += 1;
    (
        StatusCode::CREATED,
        Json(json!({
            "number": *number,
            "title": "Approval E2E",
            "state": "open",
            "html_url": format!("https://github.com/octocat/demo/issues/{number}")
        })),
    )
}

async fn call_json<Req: serde::Serialize, Res: serde::de::DeserializeOwned>(
    kernel: &Kernel,
    service: &str,
    method: &str,
    req: &Req,
) -> Result<Res, Box<dyn Error>> {
    let out = kernel
        .call_service(service, method, Payload::json(req)?)
        .await?;
    Ok(out.parse_json()?)
}

async fn ui_dispatch(kernel: &Kernel, req: UiActionReq) -> Result<UiActionRes, Box<dyn Error>> {
    call_json(
        kernel,
        services::UI,
        "dispatch_action",
        &json!({
            "surface_id": req.surface_id,
            "plugin_id": req.plugin_id,
            "service": req.service,
            "action_id": req.action_id,
            "payload": req.payload
        }),
    )
    .await
}

fn action(service: &str, action_id: &str, payload: Value) -> UiActionReq {
    UiActionReq {
        surface_id: "e2e".to_owned(),
        plugin_id: String::new(),
        service: service.to_owned(),
        action_id: action_id.to_owned(),
        payload,
    }
}

async fn resolve_decision(
    kernel: &Kernel,
    request_id: &str,
    action_id: &str,
) -> Result<UiActionRes, Box<dyn Error>> {
    ui_dispatch(
        kernel,
        action(
            services::DECISIONS,
            "resolve",
            json!({"request_id": request_id, "action_id": action_id}),
        ),
    )
    .await
}

fn issue_checkpoint(
    session_id: &str,
    call_id: &str,
    title: &str,
    request_id: String,
) -> LoopCheckpoint {
    LoopCheckpoint {
        session_id: session_id.to_owned(),
        turn_id: 1,
        step: 0,
        max_steps: 1,
        phase: LoopPhase::PendingApproval {
            call_id: call_id.to_owned(),
            request_id,
        },
        messages: vec![ChatMessage {
            role: "assistant".to_owned(),
            content: String::new(),
            images: Vec::new(),
            tool_calls: vec![ToolCall {
                id: call_id.to_owned(),
                name: "github_create_issue".to_owned(),
                arguments: json!({
                    "owner": "octocat",
                    "repo": "demo",
                    "title": title
                })
                .to_string(),
            }],
            tool_call_id: None,
        }],
        drop_on_compaction_indices: Vec::new(),
        model_config: ModelConfig {
            provider: "mock".to_owned(),
            model: "mock-v1".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
            account_id: None,
            permission_mode: None,
        },
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    }
}

async fn save_issue_checkpoint(
    kernel: &Kernel,
    session_id: &str,
    call_id: &str,
    title: &str,
    request_id: String,
) -> Result<(), Box<dyn Error>> {
    let checkpoint = issue_checkpoint(session_id, call_id, title, request_id);
    let _: Value = call_json(
        kernel,
        services::SESSION,
        "save_checkpoint",
        &serde_json::to_value(CheckpointSaveReq {
            session_id: session_id.to_owned(),
            checkpoint: serde_json::to_value(&checkpoint)?,
        })?,
    )
    .await?;
    Ok(())
}

async fn invoke_issue(
    kernel: &Kernel,
    session_id: &str,
    call_id: &str,
    title: &str,
) -> Result<InvokeToolRes, Box<dyn Error>> {
    let req = InvokeToolReq {
        session_id: session_id.to_owned(),
        tool_name: "github_create_issue".to_owned(),
        arguments: json!({
            "owner": "octocat",
            "repo": "demo",
            "title": title
        }),
        invocation: Some(ToolInvocation {
            turn_id: Some(1),
            call_id: Some(call_id.to_owned()),
            external: false,
        }),
    };
    let res: InvokeToolRes = call_json(
        kernel,
        services::TOOLS,
        "invoke",
        &serde_json::to_value(req)?,
    )
    .await?;
    if let Some(pending) = &res.pending {
        save_issue_checkpoint(
            kernel,
            session_id,
            call_id,
            title,
            pending.request_id.clone(),
        )
        .await?;
    }
    Ok(res)
}

async fn snapshot_text(kernel: &Kernel) -> Result<String, Box<dyn Error>> {
    let snap: Value = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    Ok(snap.to_string())
}

async fn shell(
    kernel: &Kernel,
    session_id: &str,
    command: &str,
) -> Result<nacho_contracts::projects::ShellRunRes, Box<dyn Error>> {
    call_json(
        kernel,
        services::SHELL_LOCAL,
        "run",
        &json!({
            "cwd": ".",
            "command": command,
            "session_id": session_id,
            "timeout_ms": 5000
        }),
    )
    .await
}

async fn create_session(kernel: &Kernel, id: &str) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(
        kernel,
        services::SESSION,
        "create_session",
        &CreateSessionReq {
            id: id.to_owned(),
            title: format!("GitHub approval {id}"),
        },
    )
    .await?;
    Ok(())
}

async fn configure_kernel(kernel: &Kernel, github_addr: SocketAddr) -> Result<(), Box<dyn Error>> {
    let _: Value = call_json(
        kernel,
        services::STORAGE,
        "kv_put",
        &json!({
            "namespace":"runtime_cf","key":"config","value":{
                "worker_url":format!("http://{github_addr}"),"account":"test",
                "device_id":"test","api_token":"ndev_test"
            }
        }),
    )
    .await?;
    let _: Value = call_json(
        kernel,
        services::RUNTIMES,
        "register",
        &json!({"target":{
            "id":"cloudflare","label":"Cloud","plugin_id":"nacho.runtime.cloudflare",
            "service":"service.runtime.cloudflare","icon":"cloud","description":"",
            "readiness":"ready","capabilities":["integration_settings_v1"]
        }}),
    )
    .await?;
    let configured: Value = call_json(kernel, services::GITHUB, "status", &Value::Null).await?;
    assert_eq!(configured["account"], "octocat");
    Ok(())
}

async fn setup_kernel(
    github_addr: SocketAddr,
) -> Result<(Kernel, Arc<rpc_acp::RpcAcpPlugin>), Box<dyn Error>> {
    let (kernel, rpc) = boot_full_kernel(None).await?;
    create_session(&kernel, "s1").await?;
    create_session(&kernel, "s2").await?;
    let select = ui_dispatch(
        &kernel,
        action(
            "service.ui.shell",
            "select_session",
            json!({"session_id": "s1"}),
        ),
    )
    .await?;
    assert!(select.ok);
    configure_kernel(&kernel, github_addr).await?;
    let ask = ui_dispatch(
        &kernel,
        action(
            services::GITHUB,
            "set_write_policy",
            json!({"policy": "ask"}),
        ),
    )
    .await?;
    assert!(ask.ok, "{ask:?}");
    Ok((kernel, rpc))
}

async fn verify_pending_card_and_approve(
    kernel: &Kernel,
    github: &Arc<GithubState>,
) -> Result<String, Box<dyn Error>> {
    let pending = invoke_issue(kernel, "s1", "call-1", "First issue").await?;
    let request_id = pending
        .pending
        .as_ref()
        .ok_or("expected pending approval")?
        .request_id
        .clone();
    assert!(github.mutations.lock().unwrap().is_empty());
    kernel.drain_events().await;
    let rendered = snapshot_text(kernel).await?;
    assert!(
        rendered.contains("GitHub write approval required"),
        "{rendered}"
    );
    assert!(
        rendered.contains("Auto Accept for All Threads")
            && rendered.contains("always_accept_thread"),
        "{rendered}"
    );
    assert!(rendered.contains("For you"), "{rendered}");
    assert!(rendered.contains(&format!("decision-pending-{request_id}")), "{rendered}");
    let approved = resolve_decision(kernel, &request_id, "accept").await?;
    assert!(approved.ok, "{approved:?}");
    assert_eq!(github.mutations.lock().unwrap().as_slice(), ["POST issue"]);
    Ok(request_id)
}

async fn verify_reject_and_always(
    kernel: &Kernel,
    github: &Arc<GithubState>,
) -> Result<(), Box<dyn Error>> {
    let rejected_pending = invoke_issue(kernel, "s1", "call-2", "Rejected issue").await?;
    let rejected_id = rejected_pending
        .pending
        .as_ref()
        .ok_or("expected pending approval")?
        .request_id
        .clone();
    let rejected = resolve_decision(kernel, &rejected_id, "reject").await?;
    assert!(rejected.ok, "{rejected:?}");
    assert_eq!(github.mutations.lock().unwrap().len(), 1);

    let always_pending = invoke_issue(kernel, "s1", "call-3", "Always issue").await?;
    let always_id = always_pending
        .pending
        .as_ref()
        .ok_or("expected pending approval")?
        .request_id
        .clone();
    let always = resolve_decision(kernel, &always_id, "always_accept").await?;
    assert!(always.ok, "{always:?}");
    let auto = invoke_issue(kernel, "s1", "call-4", "Automatic issue").await?;
    assert!(auto.ok && auto.pending.is_none(), "{auto:?}");
    assert_eq!(github.mutations.lock().unwrap().len(), 3);
    Ok(())
}

async fn switch_write_policy(
    kernel: &Kernel,
    policy: &str,
    expected: &str,
) -> Result<(), Box<dyn Error>> {
    let switched = ui_dispatch(
        kernel,
        action(
            services::GITHUB,
            "set_write_policy",
            json!({"policy": policy}),
        ),
    )
    .await?;
    assert!(switched.ok, "{switched:?}");
    kernel.drain_events().await;
    let rendered = snapshot_text(kernel).await?;
    assert!(rendered.contains(expected), "{rendered}");
    Ok(())
}

async fn verify_settings_section(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let _ = ui_dispatch(
        kernel,
        action(
            "service.ui.conversation",
            "set_settings_tab",
            json!({"tab": "github"}),
        ),
    )
    .await?;
    kernel.drain_events().await;
    let rendered = snapshot_text(kernel).await?;
    assert!(!rendered.contains("Import gh CLI login"), "{rendered}");
    assert!(rendered.contains("Repository rules"), "{rendered}");
    assert!(rendered.contains("Add repository"), "{rendered}");
    assert!(rendered.contains("Connected as octocat"), "{rendered}");
    assert!(
        rendered.contains("Nacho asks before writing unless a rule or approval allows it."),
        "{rendered}"
    );
    switch_write_policy(
        kernel,
        "full_access",
        "Nacho can write without asking by default. Rules can still restrict access or branches.",
    )
    .await?;
    switch_write_policy(
        kernel,
        "ask",
        "Nacho asks before writing unless a rule or approval allows it.",
    )
    .await?;
    let _ = ui_dispatch(
        kernel,
        action(
            "service.ui.conversation",
            "set_settings_tab",
            json!({"tab": "agents"}),
        ),
    )
    .await?;
    let select = ui_dispatch(
        kernel,
        action(
            "service.ui.shell",
            "select_session",
            json!({"session_id": "s1"}),
        ),
    )
    .await?;
    assert!(select.ok);
    Ok(())
}

async fn verify_mcp_returns_approval_required(
    kernel: &Kernel,
    rpc: Arc<rpc_acp::RpcAcpPlugin>,
    github: &Arc<GithubState>,
) -> Result<(), Box<dyn Error>> {
    let reset = ui_dispatch(
        kernel,
        action(services::GITHUB, "reset_write_grants", Value::Null),
    )
    .await?;
    assert!(reset.ok);
    let scoped = KvPutReq {
        namespace: "mcp_turn_tokens".to_owned(),
        key: "mcp-token-s2".to_owned(),
        value: json!("s2"),
    };
    let _: Value = call_json(kernel, services::STORAGE, "kv_put", &scoped).await?;
    let router = build_router_with_token(kernel.clone(), rpc, Some("master".to_owned()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let client = reqwest::Client::new();
    let reply = client
        .post(format!("http://{addr}/sessions/s2/mcp"))
        .header("authorization", "Bearer mcp-token-s2")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "github_create_issue",
                "arguments": {"owner": "octocat", "repo": "demo", "title": "MCP issue"}
            }
        }))
        .timeout(Duration::from_secs(5))
        .send()
        .await?;
    assert_eq!(reply.status(), StatusCode::OK);
    let body: Value = reply.json().await?;
    let text = body["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(body["result"]["isError"] == true, "{body}");
    assert!(text.contains("Approval required"), "{body}");
    assert_eq!(github.mutations.lock().unwrap().len(), 3);
    Ok(())
}

async fn verify_local_shell_unblocked(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let version = shell(kernel, "s1", "git --version").await?;
    assert_eq!(version.exit_code, 0, "{version:?}");
    let path = shell(kernel, "s1", "printf '%s' \"$PATH\"").await?;
    assert_eq!(path.exit_code, 0, "{path:?}");
    assert!(!path.stdout.contains("nacho-shell-"), "{path:?}");
    let policy = kernel
        .call_service(
            services::SHELL_LOCAL,
            "set_shell_policy",
            Payload::json(&json!({ "plugin_id": "test" }))?,
        )
        .await;
    assert!(policy.is_err(), "shell policy RPC should be removed");
    Ok(())
}

async fn verify_reset_and_pending_state(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let reset = ui_dispatch(
        kernel,
        action(services::GITHUB, "reset_write_grants", Value::Null),
    )
    .await?;
    assert!(reset.ok);
    let pending_after_reset = invoke_issue(kernel, "s1", "call-5", "After reset").await?;
    assert!(pending_after_reset.pending.is_some());
    let state: Value = call_json(kernel, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["write_policy"], "ask");
    let pending_items = state["pending"].as_array().cloned().unwrap_or_default();
    assert_eq!(pending_items.len(), 2, "{state}");
    assert!(pending_items.iter().any(|item| item["session_id"] == "s1"));
    assert!(pending_items.iter().any(|item| item["session_id"] == "s2"));
    let stored = call_json::<_, nacho_contracts::storage::KvGetRes>(
        kernel,
        services::STORAGE,
        "kv_get",
        &serde_json::to_value(KvGetReq {
            namespace: "github".to_owned(),
            key: "write_policy".to_owned(),
        })?,
    )
    .await?;
    assert!(stored.value.is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn github_step_up_approval_ui_mcp_shell_and_persistence() -> Result<(), Box<dyn Error>> {
    let (github_addr, github) = spawn_github().await?;
    let (kernel, rpc) = setup_kernel(github_addr).await?;
    verify_pending_card_and_approve(&kernel, &github).await?;
    verify_settings_section(&kernel).await?;
    verify_reject_and_always(&kernel, &github).await?;
    verify_mcp_returns_approval_required(&kernel, rpc, &github).await?;
    verify_local_shell_unblocked(&kernel).await?;
    verify_reset_and_pending_state(&kernel).await?;
    Ok(())
}

fn pending_loop_checkpoint(request_id: String) -> LoopCheckpoint {
    LoopCheckpoint {
        session_id: "s1".to_owned(),
        turn_id: 1,
        step: 0,
        max_steps: 4,
        phase: LoopPhase::PendingApproval {
            call_id: "call-loop".to_owned(),
            request_id,
        },
        messages: vec![ChatMessage {
            role: "assistant".to_owned(),
            content: String::new(),
            images: Vec::new(),
            tool_calls: vec![ToolCall {
                id: "call-loop".to_owned(),
                name: "github_create_issue".to_owned(),
                arguments: json!({
                    "owner": "octocat",
                    "repo": "demo",
                    "title": "Loop issue"
                })
                .to_string(),
            }],
            tool_call_id: None,
        }],
        drop_on_compaction_indices: Vec::new(),
        model_config: ModelConfig {
            provider: "mock".to_owned(),
            model: "mock-v1".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
            account_id: None,
            permission_mode: None,
        },
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    }
}

async fn assert_loop_resumed(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let events: GetEventsRes = call_json(
            kernel,
            services::SESSION,
            "get_events",
            &serde_json::to_value(GetEventsReq {
                session_id: "s1".to_owned(),
                after_seq: 0,
                limit: None,
            })?,
        )
        .await?;
        let has_result = events
            .events
            .iter()
            .any(|event| event.kind == "tool_result");
        let has_answer = events.events.iter().any(|event| {
            event.kind == "assistant_message"
                && event.payload["content"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("Done. Tool output:")
        });
        if has_result && has_answer {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("loop did not resume after approval".into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn approved_native_loop_tool_resumes_and_completes() -> Result<(), Box<dyn Error>> {
    let (github_addr, github) = spawn_github().await?;
    let (kernel, _rpc) = setup_kernel(github_addr).await?;
    let pending = invoke_issue(&kernel, "s1", "call-loop", "Loop issue").await?;
    let request_id = pending
        .pending
        .as_ref()
        .ok_or("expected pending approval")?
        .request_id
        .clone();
    let checkpoint = pending_loop_checkpoint(request_id.clone());
    let _: Value = call_json(
        &kernel,
        services::SESSION,
        "save_checkpoint",
        &serde_json::to_value(CheckpointSaveReq {
            session_id: "s1".to_owned(),
            checkpoint: serde_json::to_value(&checkpoint)?,
        })?,
    )
    .await?;
    let approved = resolve_decision(&kernel, &request_id, "accept").await?;
    assert!(approved.ok, "{approved:?}");
    assert_eq!(github.mutations.lock().unwrap().len(), 1);
    assert_loop_resumed(&kernel).await
}

#[tokio::test(flavor = "multi_thread")]
async fn new_turn_supersedes_pending_approval_and_cancels_it() -> Result<(), Box<dyn Error>> {
    let (github_addr, github) = spawn_github().await?;
    let (kernel, _rpc) = setup_kernel(github_addr).await?;
    let pending = invoke_issue(&kernel, "s1", "call-supersede", "Superseded issue").await?;
    let request_id = pending
        .pending
        .as_ref()
        .ok_or("expected pending approval")?
        .request_id
        .clone();
    let new_turn = RunTurnReq {
        session_id: "s1".to_owned(),
        prompt: "Start over".to_owned(),
        images: Vec::new(),
        attachments: Vec::new(),
        model_config: ModelConfig {
            provider: "mock".to_owned(),
            model: "mock-v1".to_owned(),
            base_url: None,
            api_key: None,
            max_tokens: None,
            reasoning_effort: None,
            account_id: None,
            permission_mode: None,
        },
        max_steps: 4,
        step_budget: Some(0),
        supports_vision: None,
        context_window: None,
    };
    let _: Value = call_json(
        &kernel,
        services::LOOP,
        "run_turn",
        &serde_json::to_value(new_turn)?,
    )
    .await?;
    let state: Value = call_json(&kernel, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["pending"], json!([]), "{state}");
    let listed: Value = call_json(
        &kernel,
        services::DECISIONS,
        "list",
        &serde_json::to_value(nacho_contracts::decision::ListDecisionsReq {
            session_id: Some("s1".to_owned()),
            include_resolved: true,
        })?,
    )
    .await?;
    let record = listed["decisions"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == request_id))
        .ok_or("missing cancelled decision")?;
    assert_eq!(record["status"], "cancelled", "{record}");
    let stale = resolve_decision(&kernel, &request_id, "accept").await?;
    assert!(!stale.ok, "{stale:?}");
    assert!(github.mutations.lock().unwrap().is_empty());
    Ok(())
}

async fn assert_precondition_failure(
    kernel: &Kernel,
    github: &Arc<GithubState>,
    request_id: &str,
    resolved: &UiActionRes,
) -> Result<(), Box<dyn Error>> {
    assert!(!resolved.ok, "{resolved:?}");
    let message = resolved.message.as_deref().unwrap_or_default();
    assert!(message.contains("account changed"), "{resolved:?}");
    assert!(github.mutations.lock().unwrap().is_empty());
    let state: Value = call_json(kernel, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["pending"], json!([]), "{state}");
    let listed: Value = call_json(
        kernel,
        services::DECISIONS,
        "list",
        &serde_json::to_value(nacho_contracts::decision::ListDecisionsReq {
            session_id: Some("s1".to_owned()),
            include_resolved: true,
        })?,
    )
    .await?;
    let record = listed["decisions"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == request_id))
        .ok_or("missing decision record")?;
    assert_eq!(record["status"], "failed", "{record}");
    assert_eq!(record["result"]["ok"], false, "{record}");
    assert!(
        record["result"]["output"]
            .as_str()
            .unwrap_or_default()
            .contains("account changed"),
        "{record}"
    );
    let events: GetEventsRes = call_json(
        kernel,
        services::SESSION,
        "get_events",
        &serde_json::to_value(GetEventsReq {
            session_id: "s1".to_owned(),
            after_seq: 0,
            limit: None,
        })?,
    )
    .await?;
    assert!(events.events.iter().any(|event| {
        event.kind == "tool_result"
            && event.payload["result"]["summary"]
                .as_str()
                .unwrap_or_default()
                .contains("account changed")
    }));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_accept_precondition_settles_both_records_and_delivers_error()
-> Result<(), Box<dyn Error>> {
    let (github_addr, github) = spawn_github().await?;
    let (kernel, _rpc) = setup_kernel(github_addr).await?;
    let pending = invoke_issue(&kernel, "s1", "call-precondition", "Precondition issue").await?;
    let request_id = pending
        .pending
        .as_ref()
        .ok_or("expected pending approval")?
        .request_id
        .clone();
    github.account.lock().unwrap()["credential_generation"] = json!(2);
    kernel.drain_events().await;
    let resolved = resolve_decision(&kernel, &request_id, "accept").await?;
    assert_precondition_failure(&kernel, &github, &request_id, &resolved).await
}

fn run_git(dir: &std::path::Path, args: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn prepare_push_repo(remote_url: &str) -> Result<(PathBuf, String, String, String), Box<dyn Error>> {
    let temp = std::env::temp_dir().join(format!("nacho-push-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp)?;
    run_git(&temp, &["init", "-q"])?;
    run_git(&temp, &["config", "user.email", "e2e@example.test"])?;
    run_git(&temp, &["config", "user.name", "E2E"])?;
    std::fs::write(temp.join("file.txt"), "hello\n")?;
    run_git(&temp, &["add", "file.txt"])?;
    run_git(&temp, &["commit", "-qm", "initial"])?;
    run_git(&temp, &["remote", "add", "origin", remote_url])?;
    let branch = run_git(&temp, &["branch", "--show-current"])?;
    let remote_head = run_git(&temp, &["rev-parse", "HEAD"])?;
    std::fs::write(temp.join("file.txt"), "hello again\n")?;
    run_git(&temp, &["add", "file.txt"])?;
    run_git(&temp, &["commit", "-qm", "second"])?;
    let head = run_git(&temp, &["rev-parse", "HEAD"])?;
    Ok((temp, branch, remote_head, head))
}

#[tokio::test(flavor = "multi_thread")]
async fn push_prepares_exact_real_local_commit_for_approval() -> Result<(), Box<dyn Error>> {
    let (github_addr, github) = spawn_github().await?;
    let (kernel, _rpc) = setup_kernel(github_addr).await?;
    let (temp, branch, remote_head, head) =
        prepare_push_repo("https://github.com/octocat/demo.git").await?;
    *github.remote_branch.lock().unwrap() = Some((branch.clone(), remote_head.clone()));
    let project: Value = call_json(
        &kernel,
        services::PROJECTS,
        "add",
        &json!({"path": temp.to_string_lossy(), "name": "push-e2e"}),
    )
    .await?;
    let _: Value = call_json(
        &kernel,
        services::PROJECTS,
        "bind_session",
        &json!({"session_id": "s1", "project_id": project["id"]}),
    )
    .await?;
    let pending = call_json::<_, InvokeToolRes>(
        &kernel,
        services::TOOLS,
        "invoke",
        &serde_json::to_value(InvokeToolReq {
            session_id: "s1".to_owned(),
            tool_name: "github_push".to_owned(),
            arguments: json!({"branch": branch}),
            invocation: Some(ToolInvocation {
                turn_id: Some(1),
                call_id: Some("push-call".to_owned()),
                external: false,
            }),
        })?,
    )
    .await?;
    assert!(pending.pending.is_some(), "{pending:?}");
    let state: Value = call_json(&kernel, services::GITHUB, "write_state", &Value::Null).await?;
    let request = &state["pending"][0];
    assert_eq!(request["op"]["source_sha"], head);
    assert_eq!(request["op"]["expected_remote_sha"], remote_head);
    assert_eq!(request["op"]["branch"], branch);
    assert_eq!(
        request["summary"],
        "Push branch ".to_owned() + &branch + " to octocat/demo"
    );
    let _ = std::fs::remove_dir_all(&temp);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn full_access_default_and_policy_persist_across_restart() -> Result<(), Box<dyn Error>> {
    let (github_addr, github) = spawn_github().await?;
    let dir = std::env::temp_dir().join(format!("nacho-github-persist-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let db = dir.join("nacho.sqlite");
    let (kernel, _rpc) = boot_full_kernel_with_options(Some(&db), false).await?;
    create_session(&kernel, "s1").await?;
    configure_kernel(&kernel, github_addr).await?;
    let state: Value = call_json(&kernel, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["write_policy"], "full_access");
    let first = invoke_issue(&kernel, "s1", "persist-1", "Default issue").await?;
    assert!(first.ok && first.pending.is_none(), "{first:?}");
    assert_eq!(github.mutations.lock().unwrap().len(), 1);
    let ask = ui_dispatch(
        &kernel,
        action(
            services::GITHUB,
            "set_write_policy",
            json!({"policy": "ask"}),
        ),
    )
    .await?;
    assert!(ask.ok, "{ask:?}");
    drop(kernel);

    let (restarted, _rpc) = boot_full_kernel_with_options(Some(&db), false).await?;
    configure_kernel(&restarted, github_addr).await?;
    let state: Value =
        call_json(&restarted, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["write_policy"], "ask");
    let pending = invoke_issue(&restarted, "s1", "persist-2", "Ask issue").await?;
    let request_id = pending
        .pending
        .as_ref()
        .ok_or("expected pending approval")?
        .request_id
        .clone();
    let always = resolve_decision(&restarted, &request_id, "always_accept").await?;
    assert!(always.ok, "{always:?}");
    assert_eq!(github.mutations.lock().unwrap().len(), 2);
    drop(restarted);

    let (final_kernel, _rpc) = boot_full_kernel_with_options(Some(&db), false).await?;
    configure_kernel(&final_kernel, github_addr).await?;
    let state: Value =
        call_json(&final_kernel, services::GITHUB, "write_state", &Value::Null).await?;
    assert_eq!(state["write_policy"], "full_access");
    let next = invoke_issue(&final_kernel, "s1", "persist-3", "After restart").await?;
    assert!(next.ok && next.pending.is_none(), "{next:?}");
    assert_eq!(github.mutations.lock().unwrap().len(), 3);
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn thread_approval_is_isolated_and_can_be_cleared() -> Result<(), Box<dyn Error>> {
    let (addr, github) = spawn_github().await?;
    let (kernel, _rpc) = setup_kernel(addr).await?;
    let pending = invoke_issue(&kernel, "s1", "first", "First").await?;
    let request_id = pending.pending.ok_or("expected approval")?.request_id;
    kernel.drain_events().await;
    let card = snapshot_text(&kernel).await?;
    for label in [
        "split_primary",
        "split_menu",
        "Accept once",
        "Always accept",
        "this thread only",
    ] {
        assert!(card.contains(label), "missing {label}");
    }
    let accepted = resolve_decision(&kernel, &request_id, "always_accept_thread").await?;
    assert!(accepted.ok, "{accepted:?}");
    let second = invoke_issue(&kernel, "s1", "second", "Second").await?;
    assert!(second.ok && second.pending.is_none());
    assert!(
        invoke_issue(&kernel, "s2", "other", "Other")
            .await?
            .pending
            .is_some()
    );
    let clear = ui_dispatch(
        &kernel,
        action(
            services::GITHUB,
            "cloud_clear_thread_grants",
            json!({"policy":"ask","expected_generation":1,"expected_policy_revision":1}),
        ),
    )
    .await?;
    assert!(clear.ok);
    assert!(
        invoke_issue(&kernel, "s1", "cleared", "Cleared")
            .await?
            .pending
            .is_some()
    );
    assert_eq!(github.mutations.lock().unwrap().len(), 2);
    Ok(())
}
