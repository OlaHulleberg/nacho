use nacho_contracts::agent::{ResumeReq, RunTurnReq, TurnRes};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::runtime::{SetDefaultRuntimeReq, SetThreadRuntimeReq};
use nacho_contracts::services;
use nacho_contracts::session::{CreateSessionReq, ForkSessionReq, ListSessionsRes, SessionMeta};
use nacho_contracts::ui::{RegisterUiProviderReq, UiActionReq, UiActionRes, UiSlot};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, decode, encode};
use crate::manifest::{ID, SERVICE};
use crate::nodes::hash_id;
use crate::render;
use crate::runtime;
use crate::state::{self, StudioState};

pub(crate) const PRIORITY: i32 = 100;

pub(crate) async fn mount<H: Host>(host: &H) -> Result<(), HostError> {
    let request = RegisterUiProviderReq {
        id: "nacho.ui.conversation.center-stage".to_owned(),
        plugin_id: ID.to_owned(),
        service: SERVICE.to_owned(),
        slot: UiSlot::Named {
            name: "center_stage".to_owned(),
        },
        priority: PRIORITY,
    };
    let _ = call_void(host, services::UI, "register_provider", &request).await;
    Ok(())
}

pub(crate) async fn dispatch<H: Host>(
    host: &H,
    service: &str,
    method: &str,
    input: Value,
) -> Result<Value, HostError> {
    if service != SERVICE {
        return Err(unknown(service, method));
    }
    match method {
        "render_ui" => render::render(host).await,
        "ui_action" => ui_action(host, decode(input)?).await,
        _ => Err(unknown(service, method)),
    }
}

async fn ui_action<H: Host>(host: &H, request: UiActionReq) -> Result<Value, HostError> {
    let response = match request.action_id.as_str() {
        "send_prompt" => send_prompt(host, &request.payload).await?,
        "send_quick_prompt" => quick_prompt(host, &request.payload).await?,
        "resume" => resume(host).await?,
        "cycle_runtime" => cycle_runtime(host).await?,
        "fork_session" => fork_session(host).await?,
        "open_file" => open_file(host, &request.payload).await?,
        "attach" => UiActionRes {
            ok: true,
            message: Some("attachments unavailable".to_owned()),
            data: Value::Null,
        },
        other => failed(format!("unsupported action {other}")),
    };
    encode(&response)
}

async fn send_prompt<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(prompt) = prompt_text(payload) else {
        return Ok(failed("empty prompt".to_owned()));
    };
    run_prompt(host, &prompt).await
}

async fn quick_prompt<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(prompt) = state::payload_string(payload, "prompt") else {
        return Ok(failed("missing prompt".to_owned()));
    };
    run_prompt(host, &prompt).await
}

fn prompt_text(payload: &Value) -> Option<String> {
    let text = payload.get("text").and_then(Value::as_str).or_else(|| {
        payload
            .get("fields")
            .and_then(|fields| fields.get("prompt"))
            .and_then(Value::as_str)
    })?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

async fn run_prompt<H: Host>(host: &H, prompt: &str) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let session_id = ensure_session(host, &mut studio, prompt).await?;
    let request = RunTurnReq {
        session_id,
        prompt: prompt.to_owned(),
        model_config: model_config(&studio),
        max_steps: 12,
        step_budget: None,
    };
    let response = dispatch_turn(host, &request).await?;
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(response)
}

async fn dispatch_turn<H: Host>(host: &H, request: &RunTurnReq) -> Result<UiActionRes, HostError> {
    match call_json::<_, _, TurnRes>(host, services::RUNTIMES, "run_turn", request).await {
        Ok(turn) => Ok(done(encode(&turn)?)),
        Err(error) if runtime::unavailable(&error) => {
            let turn: TurnRes = call_json(host, services::LOOP, "run_turn", request).await?;
            Ok(done(encode(&turn)?))
        }
        Err(error) => Ok(failure(error)),
    }
}

async fn cycle_runtime<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let studio = state::load(host).await?;
    let list = runtime::list(host).await;
    if list.runtimes.len() <= 1 {
        return Ok(done(Value::Null));
    }
    let current = runtime::active_id(host, studio.selected_session_id.as_deref(), &list).await;
    let Some(next_id) = runtime::next_id(&list.runtimes, &current) else {
        return Ok(done(Value::Null));
    };
    apply_runtime(host, studio.selected_session_id.as_deref(), &next_id).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "runtime_id": next_id })))
}

async fn apply_runtime<H: Host>(
    host: &H,
    session_id: Option<&str>,
    runtime_id: &str,
) -> Result<(), HostError> {
    if let Some(session_id) = session_id {
        let request = SetThreadRuntimeReq {
            session_id: session_id.to_owned(),
            runtime_id: runtime_id.to_owned(),
        };
        call_void(host, services::RUNTIMES, "set_thread_runtime", &request).await
    } else {
        let request = SetDefaultRuntimeReq {
            runtime_id: runtime_id.to_owned(),
        };
        call_void(host, services::RUNTIMES, "set_default", &request).await
    }
}

async fn ensure_session<H: Host>(
    host: &H,
    studio: &mut StudioState,
    prompt: &str,
) -> Result<String, HostError> {
    if let Some(id) = studio.selected_session_id.clone() {
        return Ok(id);
    }
    let sessions: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &Value::Null).await?;
    let id = hash_id(
        "sess",
        &format!("turn:{}:{prompt}", sessions.sessions.len()),
    );
    let request = CreateSessionReq {
        id: id.clone(),
        title: title_from(prompt),
    };
    let _: SessionMeta = call_json(host, services::SESSION, "create_session", &request).await?;
    studio.selected_session_id = Some(id.clone());
    Ok(id)
}

fn title_from(prompt: &str) -> String {
    let title: String = prompt.trim().chars().take(36).collect();
    if title.is_empty() {
        "New Session".to_owned()
    } else {
        title
    }
}

fn model_config(studio: &StudioState) -> ModelConfig {
    ModelConfig {
        provider: studio.model_provider.clone(),
        model: studio.model_name.clone(),
        base_url: None,
        api_key: None,
        max_tokens: None,
    }
}

async fn resume<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let studio = state::load(host).await?;
    let Some(session_id) = studio.selected_session_id.clone() else {
        return Ok(failed("no session selected".to_owned()));
    };
    let request = ResumeReq {
        session_id,
        step_budget: None,
    };
    let response = dispatch_resume(host, &request).await?;
    state::emit_updated(host).await?;
    Ok(response)
}

async fn dispatch_resume<H: Host>(host: &H, request: &ResumeReq) -> Result<UiActionRes, HostError> {
    match call_json::<_, _, TurnRes>(host, services::RUNTIMES, "resume", request).await {
        Ok(turn) => Ok(done(encode(&turn)?)),
        Err(error) if runtime::unavailable(&error) => {
            let turn: TurnRes = call_json(host, services::LOOP, "resume", request).await?;
            Ok(done(encode(&turn)?))
        }
        Err(error) => Ok(failure(error)),
    }
}

async fn fork_session<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let Some(source) = studio.selected_session_id.clone() else {
        return Ok(failed("no session selected".to_owned()));
    };
    let sessions: ListSessionsRes =
        call_json(host, services::SESSION, "list_sessions", &Value::Null).await?;
    let title = sessions
        .sessions
        .iter()
        .find(|session| session.id == source)
        .map_or_else(|| "Thread".to_owned(), |session| session.title.clone());
    let id = hash_id("fork", &format!("{source}:{}", sessions.sessions.len()));
    let request = ForkSessionReq {
        source_session_id: source,
        new_session_id: id.clone(),
        title: format!("Fork of {title}"),
        up_to_seq: None,
    };
    let _: SessionMeta = call_json(host, services::SESSION, "fork_session", &request).await?;
    studio.selected_session_id = Some(id.clone());
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": id })))
}

async fn open_file<H: Host>(host: &H, payload: &Value) -> Result<UiActionRes, HostError> {
    let Some(path) = state::payload_string(payload, "path") else {
        return Ok(failed("missing path".to_owned()));
    };
    let mut studio = state::load(host).await?;
    studio.selected_file = Some(path.clone());
    studio.drawer = "files".to_owned();
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "path": path })))
}

fn done(data: Value) -> UiActionRes {
    UiActionRes {
        ok: true,
        message: None,
        data,
    }
}

fn failed(message: String) -> UiActionRes {
    UiActionRes {
        ok: false,
        message: Some(message),
        data: Value::Null,
    }
}

fn failure(error: HostError) -> UiActionRes {
    let message = if error.code.is_empty() || error.code == "kernel" {
        error.message
    } else {
        format!("{}: {}", error.code, error.message)
    };
    failed(message)
}

fn unknown(service: &str, method: &str) -> HostError {
    HostError::new(
        "unknown_method",
        format!("unsupported call {service}.{method}"),
    )
}
