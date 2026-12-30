use nacho_contracts::decision::{
    CreateDecisionReq, DecisionKind, DecisionRecord, DecisionRequest, DecisionStep,
    DecisionToolBinding, ExternalQuestion, ListDecisionsReq,
};
use nacho_contracts::llm::ToolDef;
use nacho_contracts::services;
use nacho_contracts::session::{GetSessionReq, GetSessionRes};
use nacho_contracts::tools::{InvokeToolReq, InvokeToolRes, PendingToolCall, RegisterToolReq};
use serde::Deserialize;
use serde_json::json;

use crate::host::{Host, HostError, call_json, call_void, decode};
use crate::manifest::ID;
use crate::resolve;

const TOOL_NAME: &str = "ask_user";

#[derive(Debug, Deserialize)]
struct AskUserArgs {
    title: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    detail: String,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    submit_label: Option<String>,
    steps: Vec<DecisionStep>,
}

pub(crate) async fn register_tools<H: Host>(host: &H) {
    let req = RegisterToolReq {
        required_permission: None,
        plugin_id: ID.to_owned(),
        service: services::DECISIONS.to_owned(),
        def: tool_def(),
    };
    let _ = call_void(host, services::TOOLS, "register_tool", &req).await;
}

pub(crate) async fn unregister_tools<H: Host>(host: &H) {
    let _ = host
        .call(
            services::TOOLS,
            "unregister_plugin",
            json!({ "plugin_id": ID }),
        )
        .await;
}

pub(crate) async fn invoke_tool<H: Host>(
    host: &H,
    request: InvokeToolReq,
) -> Result<InvokeToolRes, HostError> {
    if request.tool_name != TOOL_NAME {
        return Err(HostError::new(
            "unknown_tool",
            format!("decisions plugin does not provide tool {}", request.tool_name),
        ));
    }
    let args: AskUserArgs = decode(request.arguments)?;
    let invocation = request.invocation.unwrap_or_default();
    let binding = DecisionToolBinding {
        session_id: request.session_id.clone(),
        call_id: invocation.call_id.unwrap_or_default(),
        turn_id: invocation.turn_id,
        external: invocation.external,
        question: None,
    };
    if let Some(existing) = find_existing(host, &binding).await? {
        return Ok(pending_result(&existing));
    }
    let record = create(host, args, binding, None, None).await?;
    Ok(pending_result(&record))
}

pub(crate) async fn external(
    host: &impl Host,
    session_id: String,
    question: ExternalQuestion,
) -> Result<(), HostError> {
    let args = AskUserArgs {
        title: "Question from the agent".to_owned(),
        summary: String::new(),
        detail: String::new(),
        icon: None,
        submit_label: Some("Send answer".to_owned()),
        steps: question.steps,
    };
    let binding = DecisionToolBinding {
        session_id,
        call_id: question.id.clone(),
        turn_id: Some(question.turn_id),
        external: true,
        question: Some(question.delivery),
    };
    create(host, args, binding, Some(question.id), question.ttl_ms).await?;
    Ok(())
}

async fn create(
    host: &impl Host,
    args: AskUserArgs,
    binding: DecisionToolBinding,
    id: Option<String>,
    ttl_ms: Option<u64>,
) -> Result<DecisionRecord, HostError> {
    let (root_session_id, thread_title) = session_display(host, &binding.session_id).await;
    let decision_request = DecisionRequest {
        session_id: binding.session_id.clone(),
        root_session_id,
        thread_title,
        plugin_id: Some(ID.to_owned()),
        icon: Some(args.icon.unwrap_or_else(|| "message-circle".to_owned())),
        title: args.title,
        summary: args.summary,
        detail: args.detail,
        review: Vec::new(),
        inbox_label: binding
            .question
            .and_then(|_| args.steps.first().map(|step| step.title.clone())),
        warning: None,
        kind: DecisionKind::Questionnaire {
            steps: args.steps,
            submit_label: args.submit_label,
        },
        handler: Default::default(),
        tool: Some(binding),
        ttl_ms,
    };
    resolve::create_record(
        host,
        CreateDecisionReq {
            id,
            request: decision_request,
        },
    )
    .await
}

async fn find_existing<H: Host>(
    host: &H,
    binding: &DecisionToolBinding,
) -> Result<Option<nacho_contracts::decision::DecisionRecord>, HostError> {
    if binding.call_id.is_empty() {
        return Ok(None);
    }
    let listed = resolve::list_records(
        host,
        ListDecisionsReq {
            session_id: Some(binding.session_id.clone()),
            include_resolved: false,
        },
    )
    .await?;
    Ok(listed.decisions.into_iter().find(|record| {
        record.request.tool.as_ref().is_some_and(|tool| {
            tool.session_id == binding.session_id && tool.call_id == binding.call_id
        })
    }))
}

fn pending_result(record: &nacho_contracts::decision::DecisionRecord) -> InvokeToolRes {
    InvokeToolRes {
        ok: false,
        summary: format!("Waiting for your answer: {}", record.request.title),
        output: format!(
            "Asked the user for input (decision {}). The turn will resume asynchronously when they answer in Nacho. Do not repeat the question in chat or retry automatically.",
            record.id
        ),
        file_path: None,
        additions: 0,
        deletions: 0,
        backend_used: None,
        exit_code: None,
        images: Vec::new(),
        pending: Some(PendingToolCall {
            request_id: record.id.clone(),
            summary: record.request.title.clone(),
            detail: record.request.summary.clone(),
        }),
    }
}

pub(crate) async fn session_display<H: Host>(
    host: &H,
    session_id: &str,
) -> (String, Option<String>) {
    let mut current = session_id.to_owned();
    let mut title = None;
    for _ in 0..16 {
        let request = GetSessionReq {
            id: current.clone(),
        };
        let Ok(res) =
            call_json::<_, _, GetSessionRes>(host, services::SESSION, "get_session", &request)
                .await
        else {
            break;
        };
        let Some(session) = res.session else {
            break;
        };
        if title.is_none() && !session.title.trim().is_empty() {
            title = Some(session.title.clone());
        }
        if !session.is_subagent() {
            return (session.id, title);
        }
        let Some(parent) = session
            .parent_session_id
            .filter(|parent| !parent.trim().is_empty() && parent != &session.id)
        else {
            return (session.id, title);
        };
        current = parent;
    }
    (current, title)
}

pub(crate) fn tool_def() -> ToolDef {
    ToolDef {
        name: TOOL_NAME.to_owned(),
        description: "Ask the user one or more structured questions and wait asynchronously for their answers before continuing. The request appears in the user's For you inbox. Use multiple steps for guided questions, single_choice for one answer, multi_choice for several answers, and text for free-form input. Do not also repeat the question in chat.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "title": { "type": "string", "description": "Short card title shown in the For you inbox." },
                "summary": { "type": "string", "description": "One-line summary of what you need." },
                "detail": { "type": "string", "description": "Optional supporting context or instructions." },
                "icon": { "type": "string", "description": "Optional icon name." },
                "submit_label": { "type": "string", "description": "Label for the final submit button." },
                "steps": {
                    "type": "array",
                    "description": "Ordered questions. The card asks one step at a time.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "id": { "type": "string", "description": "Stable step id returned in the answers." },
                            "title": { "type": "string" },
                            "description": { "type": "string" },
                            "input": {
                                "type": "object",
                                "description": "Input kind: single_choice with options, multi_choice with options and optional min/max, or text with optional placeholder/default_value/multiline/required/max_length.",
                                "properties": {
                                    "type": { "type": "string", "enum": ["single_choice", "multi_choice", "text"] },
                                    "options": {
                                        "type": "array",
                                        "items": {
                                            "type": "object",
                                            "properties": {
                                                "id": { "type": "string" },
                                                "label": { "type": "string" },
                                                "description": { "type": "string" },
                                                "icon": { "type": "string" }
                                            },
                                            "required": ["id", "label"]
                                        }
                                    },
                                    "min": { "type": "integer" },
                                    "max": { "type": "integer" },
                                    "required": { "type": "boolean" },
                                    "placeholder": { "type": "string" },
                                    "default_value": { "type": "string" },
                                    "multiline": { "type": "boolean" },
                                    "max_length": { "type": "integer" }
                                },
                                "required": ["type"]
                            }
                        },
                        "required": ["id", "title", "input"]
                    }
                }
            },
            "required": ["title", "steps"]
        }),
    }
}
