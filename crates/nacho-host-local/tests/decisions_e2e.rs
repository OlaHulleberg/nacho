#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[path = "common/boot.rs"]
mod boot;

use std::error::Error;
use std::time::Duration;

use nacho_contracts::agent::{LoopCheckpoint, LoopPhase};
use nacho_contracts::decision::ListDecisionsReq;
use nacho_contracts::llm::{ChatMessage, ModelConfig, ToolCall};
use nacho_contracts::services;
use nacho_contracts::session::{CheckpointSaveReq, CreateSessionReq, GetEventsReq, GetEventsRes};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, ToolInvocation};
use nacho_contracts::ui::{UiActionReq, UiActionRes};
use boot::boot_full_kernel;
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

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
        plugin_id: "nacho.decisions".to_owned(),
        service: service.to_owned(),
        action_id: action_id.to_owned(),
        payload,
    }
}

async fn snapshot_text(kernel: &Kernel) -> Result<String, Box<dyn Error>> {
    let snap: Value = call_json(kernel, services::UI, "get_snapshot", &Value::Null).await?;
    Ok(snap.to_string())
}

async fn setup_kernel() -> Result<Kernel, Box<dyn Error>> {
    let (kernel, _rpc) = boot_full_kernel(None).await?;
    let _: Value = call_json(
        &kernel,
        services::SESSION,
        "create_session",
        &CreateSessionReq {
            id: "s1".to_owned(),
            title: "Release checklist".to_owned(),
        },
    )
    .await?;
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
    Ok(kernel)
}

fn ask_args() -> Value {
    json!({
        "title": "Release checklist",
        "summary": "A few choices before I cut the beta.",
        "submit_label": "Send answers",
        "steps": [
            {
                "id": "scope",
                "title": "Which platform should ship first?",
                "description": "Pick one.",
                "input": {
                    "type": "single_choice",
                    "options": [
                        {"id": "mac", "label": "macOS"},
                        {"id": "linux", "label": "Linux", "description": "AppImage and deb"}
                    ]
                }
            },
            {
                "id": "targets",
                "title": "Which artifacts do you want?",
                "input": {
                    "type": "multi_choice",
                    "min": 1,
                    "max": 2,
                    "options": [
                        {"id": "dmg", "label": "DMG"},
                        {"id": "appimage", "label": "AppImage"},
                        {"id": "deb", "label": "Deb"}
                    ]
                }
            },
            {
                "id": "notes",
                "title": "Release notes tone",
                "input": {
                    "type": "text",
                    "placeholder": "One line",
                    "required": true,
                    "max_length": 120
                }
            }
        ]
    })
}

async fn ask_user(kernel: &Kernel) -> Result<InvokeToolRes, Box<dyn Error>> {
    let request = InvokeToolReq {
        session_id: "s1".to_owned(),
        tool_name: "ask_user".to_owned(),
        arguments: ask_args(),
        invocation: Some(ToolInvocation {
            turn_id: Some(1),
            call_id: Some("call-ask".to_owned()),
            external: false,
        }),
    };
    call_json(
        kernel,
        services::TOOLS,
        "invoke",
        &serde_json::to_value(request)?,
    )
    .await
}

fn pending_checkpoint(request_id: String) -> LoopCheckpoint {
    LoopCheckpoint {
        stop: None,
        pre_model_step: None,
        session_id: "s1".to_owned(),
        turn_id: 1,
        step: 0,
        max_steps: 4,
        phase: LoopPhase::PendingApproval {
            call_id: "call-ask".to_owned(),
            request_id,
        },
        messages: vec![ChatMessage {
            role: "assistant".to_owned(),
            content: String::new(),
            audio: Vec::new(),
            images: Vec::new(),
            tool_calls: vec![ToolCall {
                id: "call-ask".to_owned(),
                name: "ask_user".to_owned(),
                arguments: ask_args().to_string(),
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
            reasoning_effort_value: None,
            service_tier: None,
            account_id: None,
            permission_mode: None,
        },
        supports_audio: None,
        supports_vision: None,
        context_window: None,
        prompt_usage: None,
    }
}

async fn save_pending_checkpoint(kernel: &Kernel, request_id: &str) -> Result<(), Box<dyn Error>> {
    let checkpoint = pending_checkpoint(request_id.to_owned());
    let _: Value = call_json(
        kernel,
        services::SESSION,
        "save_checkpoint",
        &serde_json::to_value(CheckpointSaveReq {
            session_id: "s1".to_owned(),
            checkpoint: serde_json::to_value(&checkpoint)?,
        })?,
    )
    .await?;
    Ok(())
}

async fn verify_question_card(kernel: &Kernel, request_id: &str) -> Result<(), Box<dyn Error>> {
    kernel.drain_events().await;
    let rendered = snapshot_text(kernel).await?;
    assert!(rendered.contains("Release checklist"), "{rendered}");
    assert!(
        rendered.contains("Which platform should ship first?"),
        "{rendered}"
    );
    assert!(rendered.contains("For you"), "{rendered}");
    assert!(rendered.contains(&format!("decision-pending-{request_id}")), "{rendered}");
    assert!(rendered.contains("Step 1 of 3"), "{rendered}");
    let moved = ui_dispatch(
        kernel,
        action(
            services::DECISIONS,
            "select_option",
            json!({"request_id": request_id, "step_id": "scope", "option_id": "linux"}),
        ),
    )
    .await?;
    assert!(moved.ok, "{moved:?}");
    let next = ui_dispatch(
        kernel,
        action(
            services::DECISIONS,
            "next_step",
            json!({"request_id": request_id, "step_id": "scope"}),
        ),
    )
    .await?;
    assert!(next.ok, "{next:?}");
    Ok(())
}

async fn select_target(kernel: &Kernel, request_id: &str, option: &str) -> Result<UiActionRes, Box<dyn Error>> {
    ui_dispatch(
        kernel,
        action(
            services::DECISIONS,
            "select_option",
            json!({"request_id": request_id, "step_id": "targets", "option_id": option}),
        ),
    )
    .await
}

async fn answer_targets(kernel: &Kernel, request_id: &str) -> Result<(), Box<dyn Error>> {
    let rendered = snapshot_text(kernel).await?;
    assert!(rendered.contains("Which artifacts do you want?"), "{rendered}");
    assert!(select_target(kernel, request_id, "dmg").await?.ok);
    assert!(select_target(kernel, request_id, "appimage").await?.ok);
    let too_many = select_target(kernel, request_id, "deb").await?;
    assert!(!too_many.ok, "{too_many:?}");
    let next = ui_dispatch(
        kernel,
        action(
            services::DECISIONS,
            "next_step",
            json!({"request_id": request_id, "step_id": "targets"}),
        ),
    )
    .await?;
    assert!(next.ok, "{next:?}");
    Ok(())
}

async fn answer_notes(kernel: &Kernel, request_id: &str) -> Result<(), Box<dyn Error>> {
    let rendered = snapshot_text(kernel).await?;
    assert!(rendered.contains(&format!("decision-step-{request_id}-notes")));
    assert!(rendered.contains(r#""value":"Release notes tone""#));
    let field_id = format!("decision-{request_id}-notes");
    let done = ui_dispatch(
        kernel,
        action(
            services::DECISIONS,
            "next_step",
            json!({
                "request_id": request_id,
                "step_id": "notes",
                "fields": { field_id: "Friendly and short" }
            }),
        ),
    )
    .await?;
    assert!(done.ok, "{done:?}");
    kernel.drain_events().await;
    let rendered = snapshot_text(kernel).await?;
    assert!(!rendered.contains("decision-inbox"), "{rendered}");
    assert!(!rendered.contains(&format!("decision-pending-{request_id}")));
    assert!(!rendered.contains(&format!("decision-step-{request_id}-")));
    for title in [
        "Which platform should ship first?",
        "Which artifacts do you want?",
        "Release notes tone",
    ] {
        assert!(!rendered.contains(&format!(r#""value":"{title}""#)), "{title}");
    }
    Ok(())
}

async fn answer_remaining_steps(kernel: &Kernel, request_id: &str) -> Result<(), Box<dyn Error>> {
    answer_targets(kernel, request_id).await?;
    answer_notes(kernel, request_id).await
}

async fn verify_resolved(kernel: &Kernel) -> Result<(), Box<dyn Error>> {
    let listed: ListDecisionsResp = call_json(
        kernel,
        services::DECISIONS,
        "list",
        &ListDecisionsReq {
            session_id: Some("s1".to_owned()),
            include_resolved: true,
        },
    )
    .await?;
    let record = listed.decisions.first().expect("decision");
    assert_eq!(record.status, nacho_contracts::decision::DecisionStatus::Resolved);
    assert_eq!(record.answers.len(), 3);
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
        let has_result = events.events.iter().any(|event| {
            event.kind == "tool_result"
                && event.payload["result"]["output"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("Friendly and short")
        });
        let has_answer = events
            .events
            .iter()
            .any(|event| event.kind == "assistant_message");
        if has_result && has_answer {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("loop did not resume after user answered".into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ask_user_questionnaire_flows_through_for_you_and_resumes_loop()
-> Result<(), Box<dyn Error>> {
    let kernel = setup_kernel().await?;
    let pending = ask_user(&kernel).await?;
    assert!(!pending.ok, "{pending:?}");
    let request_id = pending
        .pending
        .as_ref()
        .ok_or("expected pending question")?
        .request_id
        .clone();
    let listed: Value = call_json(
        &kernel,
        services::DECISIONS,
        "list",
        &ListDecisionsReq::default(),
    )
    .await?;
    assert_eq!(listed["decisions"].as_array().map(Vec::len), Some(1));
    save_pending_checkpoint(&kernel, &request_id).await?;
    verify_question_card(&kernel, &request_id).await?;
    answer_remaining_steps(&kernel, &request_id).await?;
    verify_resolved(&kernel).await
}

#[path = "decisions/local_form.rs"]
mod local_form;

#[derive(serde::Deserialize)]
struct ListDecisionsResp {
    #[serde(default)]
    decisions: Vec<nacho_contracts::decision::DecisionRecord>,
}

#[tokio::test(flavor = "multi_thread")]
async fn external_approval_cards_preserve_always_as_primary_and_once_as_secondary()
-> Result<(), Box<dyn Error>> {
    let kernel = setup_kernel().await?;
    let params = |id: &str, action: &str| {
        json!({"session_id":"s1","params":{
            "request_id":id,"action":action,"dialog":{"title":"Tool approval","summary":"Edit notes",
                "kind":{"kind":"approval","actions":[
                    {"id":"always","style":"primary","accepted":true,"label":"Allow Always"},
                    {"id":"once","style":"secondary","accepted":true,"label":"Allow Once"},
                    {"id":"deny","style":"secondary","accepted":false,"label":"Decline"}]}}
        }})
    };
    for choice in ["always", "once", "deny"] {
        let create = params(choice, "create");
        let new: Value = call_json(&kernel, services::DECISIONS, "external", &create).await?;
        assert_eq!(new["status"], "pending");
        kernel.drain_events().await;
        let snapshot: Value =
            call_json(&kernel, services::UI, "get_snapshot", &Value::Null).await?;
        let req_id = format!("external-{choice}");
        let always = button(&snapshot, &format!("decision-{req_id}-always"))
            .ok_or("Missing primary approval")?;
        let once = button(&snapshot, &format!("decision-{req_id}-once"))
            .ok_or("Missing one-shot approval")?;
        assert_eq!(always["label"], "Allow Always");
        assert_eq!(always["variant"], "primary");
        assert_eq!(once["label"], "Allow Once");
        assert_eq!(once["variant"], "secondary");
        let selected =
            button(&snapshot, &format!("decision-{req_id}-{choice}")).ok_or("Missing approval")?;
        let req = action(services::DECISIONS, "resolve", selected["payload"].clone());
        let res = ui_dispatch(&kernel, req).await?;
        assert!(res.ok, "{res:?}");
        let resolved: Value = call_json(
            &kernel,
            services::DECISIONS,
            "external",
            &params(choice, "status"),
        )
        .await?;
        assert_eq!(resolved["action_id"], choice);
    }
    Ok(())
}

fn button<'a>(node: &'a Value, id: &str) -> Option<&'a Value> {
    if node["id"] == id {
        return Some(node);
    }
    match node {
        Value::Object(obj) => obj.values().find_map(|v| button(v, id)),
        Value::Array(list) => list.iter().find_map(|v| button(v, id)),
        _ => None,
    }
}
