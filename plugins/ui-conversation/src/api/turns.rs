use nacho_contracts::agent::{
    FollowUpApplyReq, FollowUpApplyRes, FollowUpDelivery, FollowUpListReq, FollowUpListRes,
    FollowUpMode, FollowUpOp, RunTurnReq,
};
use nacho_contracts::file_store::AttachmentRef;
use nacho_contracts::llm::{AudioAttachment, ImageAttachment};
use nacho_contracts::runtime::SetThreadRuntimeReq;
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_contracts::session::{
    AppendEventReq, CreateSessionReq, ForkSessionReq, GetEventsReq, GetEventsRes, ListSessionsRes,
    SessionMeta,
};
use nacho_contracts::tools::CancelTurnReq;
use nacho_contracts::ui::UiActionRes;
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void, encode};
use crate::pending;
use crate::projects;
use crate::providers;
use crate::runtime;
use crate::state::{self, StudioState};

use super::attachments;
use super::commands::{self, SlashOutcome};
use super::{done, failed, failure, field, update};

pub(super) async fn send_prompt<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let prompt = prompt_text(payload).unwrap_or_default();
    let images = prompt_images(payload);
    let Some(audio) = prompt_audio(payload) else {
        return Ok(failed("Invalid voice recording.".into()));
    };
    let files = attachments::prompt_attachments(payload);
    if prompt.is_empty() && audio.is_empty() && images.is_empty() && files.is_empty() {
        return Ok(failed("empty prompt".to_owned()));
    }
    let input = Prompt {
        text: &prompt,
        audio,
        images,
        files,
    };
    run_prompt(host, payload, input).await
}

pub(super) async fn quick_prompt<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    if let Some(seq) = payload["retry_seq"].as_u64() {
        return retry(host, payload, seq).await;
    }
    let Some(prompt) = state::payload_string(payload, "prompt") else {
        return Ok(failed("missing prompt".to_owned()));
    };
    let input = Prompt {
        text: &prompt,
        audio: Vec::new(),
        images: Vec::new(),
        files: Vec::new(),
    };
    run_prompt(host, payload, input).await
}

async fn retry<H: Host>(host: &H, payload: &Value, seq: u64) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let Some(id) = studio
        .selected_session_id
        .as_deref()
        .filter(|id| payload["session_id"] == *id)
    else {
        return Ok(failed("Return to the original thread to retry.".into()));
    };
    let request = GetEventsReq {
        session_id: id.into(),
        after_seq: 0,
        limit: None,
    };
    let history: GetEventsRes = call_json(host, services::SESSION, "get_events", &request).await?;
    if crate::chat::turn_running(host, Some(id)).await {
        return Ok(failed("This request has already changed.".into()));
    }
    let Some(event) = crate::events::retry_source(&history.events, seq) else {
        return Ok(failed("The original message is unavailable.".into()));
    };
    let input = Prompt {
        text: event.payload["content"].as_str().unwrap_or_default(),
        audio: prompt_audio(&event.payload).unwrap_or_default(),
        images: prompt_images(&event.payload),
        files: attachments::prompt_attachments(&event.payload),
    };
    let resolved = providers::resolve_for_session(host, Some(id)).await;
    if !resolved.ready || resolved.config.model.trim().is_empty() {
        return needs_provider(host).await;
    }
    if !input.audio.is_empty() && resolved.supports_audio != Some(true) {
        return Ok(failed(AUDIO_UNSUPPORTED.into()));
    }
    if !input.images.is_empty() && !resolved.supports_vision {
        return Ok(failed(
            "Choose a vision model to retry this message.".into(),
        ));
    }
    dispatch_prompt(host, &mut studio, input, resolved).await
}

const AUDIO_UNSUPPORTED: &str = "Choose an audio-capable model or remove the recording.";

fn prompt_audio(payload: &Value) -> Option<Vec<AudioAttachment>> {
    let Some(value) = payload.get("audio") else {
        return Some(Vec::new());
    };
    let clips: Vec<AudioAttachment> = serde::Deserialize::deserialize(value).ok()?;
    let valid = clips.len() <= 4 && clips.iter().all(|clip| {
        clip.mime_type == "audio/wav"
            && clip.size_bytes > 44
            && clip.size_bytes <= 1_920_044
            && clip.duration_ms <= 60_000
            && clip.data_base64.starts_with("UklGR")
            && clip.data_base64.len() as u64 == clip.size_bytes.div_ceil(3) * 4
    });
    valid.then_some(clips)
}

fn prompt_images(payload: &Value) -> Vec<ImageAttachment> {
    payload
        .get("images")
        .and_then(|value| serde_json::from_value::<Vec<ImageAttachment>>(value.clone()).ok())
        .unwrap_or_default()
}

fn prompt_text(payload: &Value) -> Option<String> {
    let text = field(payload, "prompt")
        .or_else(|| state::payload_string(payload, "text"))
        .or_else(|| state::payload_string(payload, "prompt"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

async fn queue_on_running(host: &impl Host, id: &str) -> bool {
    if runtime::stored_owner(host, id)
        .await
        .ok()
        .flatten()
        .is_some_and(|owner| owner != runtime::DEFAULT_ID)
    {
        let req = json!({"namespace":"loop_status","key":id});
        return host
            .call(services::STORAGE, "kv_get", req)
            .await
            .is_ok_and(|v| v["value"]["running"] == true);
    }
    crate::chat::turn_running(host, Some(id)).await
}

async fn run_prompt<H: Host>(
    host: &H,
    payload: &Value,
    input: Prompt<'_>,
) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let selected_ref = studio.selected_session_id.as_deref();
    let mode = payload
        .get("followup_mode")
        .cloned()
        .map(serde_json::from_value::<FollowUpMode>)
        .transpose();
    let Ok(mode) = mode else {
        return Ok(failed("Unknown follow-up mode.".into()));
    };
    if payload["session_id"]
        .as_str()
        .is_some_and(|id| Some(id) != selected_ref)
        || (mode.is_some() && selected_ref.is_none())
    {
        return Ok(failed(
            "Return to the original thread to send this message.".into(),
        ));
    }
    if let Some(session_id) = selected_ref
        && (mode.is_some() || queue_on_running(host, session_id).await)
    {
        if !input.images.is_empty() || !input.audio.is_empty() {
            let model = providers::resolve_for_session(host, selected_ref).await;
            if !input.audio.is_empty() && model.supports_audio != Some(true) {
                return Ok(failed(AUDIO_UNSUPPORTED.into()));
            }
            if !input.images.is_empty() && !model.supports_vision {
                return Ok(failed("Choose a vision model to send images.".into()));
            }
        }
        let op = FollowUpOp::Add {
            id: Some(random_id("fu")?),
            mode: mode.unwrap_or(FollowUpMode::Steer),
            content: input.text.into(),
            audio: input.audio,
            images: input.images,
            attachments: input.files,
        };
        return apply_followup(host, session_id, op).await;
    }
    run_idle_prompt(host, &mut studio, input).await
}

async fn run_idle_prompt(
    host: &impl Host,
    studio: &mut StudioState,
    input: Prompt<'_>,
) -> Result<UiActionRes, HostError> {
    let selected_ref = studio.selected_session_id.as_deref();
    let resolved = match selected_ref {
        Some(_) => providers::resolve_for_session(host, selected_ref).await,
        None => providers::resolve(host).await,
    };
    if !resolved.ready || resolved.config.model.trim().is_empty() {
        return needs_provider(host).await;
    }
    if !input.audio.is_empty() && resolved.supports_audio != Some(true) {
        return Ok(failed(AUDIO_UNSUPPORTED.into()));
    }
    if !input.images.is_empty() && !resolved.supports_vision {
        let model = providers::split_model_display(&resolved.config.model).0;
        let msg = format!(
            "Model {model} does not support image attachments. Switch to a vision-capable model or remove the images."
        );
        return report_prompt_error(host, studio, msg).await;
    }
    match start_turn(host, studio, input, resolved).await {
        Err(error) if error.code == "workspace_unavailable" => {
            report_prompt_error(host, studio, error.message).await
        }
        result => result,
    }
}

struct Prompt<'a> {
    text: &'a str,
    audio: Vec<AudioAttachment>,
    images: Vec<ImageAttachment>,
    files: Vec<AttachmentRef>,
}

impl Prompt<'_> {
    fn preview(&self) -> &str {
        if self.text.is_empty() && !self.audio.is_empty() {
            "Voice message"
        } else {
            self.text
        }
    }
}

async fn start_turn<H: Host>(
    host: &H,
    studio: &mut StudioState,
    input: Prompt<'_>,
    resolved: providers::Resolved,
) -> Result<UiActionRes, HostError> {
    if !input.text.starts_with('/') {
        return dispatch_prompt(host, studio, input, resolved).await;
    }
    let Prompt {
        text: prompt,
        audio,
        images,
        files,
    } = input;
    let seed = title_seed(prompt, &images, &files, &audio);
    let content = if prompt.trim().is_empty() {
        seed.as_str()
    } else {
        prompt
    };
    let session_id = prepare_session(host, studio, &seed, Some(content), &resolved).await?;
    let effective_prompt = match commands::run(host, &session_id, prompt).await {
        SlashOutcome::Send(text) => text,
        SlashOutcome::Failed(message) => {
            return report_prompt_error(host, studio, message).await;
        }
        SlashOutcome::Handled(banner) => {
            return finish_handled_command(host, studio, session_id, banner).await;
        }
    };
    let input = Prompt {
        text: &effective_prompt,
        audio,
        images,
        files,
    };
    dispatch_prompt(host, studio, input, resolved).await
}

async fn dispatch_prompt<H: Host>(
    host: &H,
    studio: &mut StudioState,
    input: Prompt<'_>,
    resolved: providers::Resolved,
) -> Result<UiActionRes, HostError> {
    let welcome = studio.selected_session_id.is_none();
    if welcome {
        pending::save(
            host,
            pending::NEW_THREAD,
            input.preview(),
            &input.images,
            &input.files,
        )
        .await?;
    }
    let published = publish_prompt(host, studio, &input, &resolved).await;
    if welcome {
        pending::clear(host, pending::NEW_THREAD).await;
    }
    let (session_id, after_seq) = published?;
    let request = RunTurnReq {
        channel_notice: None,
        queue_if_busy: true,
        automation: None,
        agent: None,
        session_id,
        prompt: input.text.into(),
        audio: input.audio,
        images: input.images,
        attachments: input.files,
        model_config: resolved.config,
        max_steps: 200,
        step_budget: None,
        supports_audio: Some(resolved.supports_audio == Some(true)),
        supports_vision: Some(resolved.supports_vision),
        context_window: resolved.context_window,
    };
    let result = dispatch_turn(host, &request, after_seq).await;
    pending::clear(host, &request.session_id).await;
    state::emit_updated(host).await?;
    result
}

async fn publish_prompt<H: Host>(
    host: &H,
    studio: &mut StudioState,
    input: &Prompt<'_>,
    resolved: &providers::Resolved,
) -> Result<(String, u64), HostError> {
    let seed = title_seed(input.text, &input.images, &input.files, &input.audio);
    let content = if input.text.trim().is_empty() {
        seed.as_str()
    } else {
        input.text
    };
    let session_id = prepare_session(host, studio, &seed, Some(content), resolved).await?;
    let after_seq =
        pending::save(host, &session_id, input.preview(), &input.images, &input.files).await?;
    studio.status_banner = None;
    let published = async {
        state::save(host, studio).await?;
        state::emit_updated(host).await
    }
    .await;
    if let Err(error) = published {
        pending::clear(host, &session_id).await;
        return Err(error);
    }
    Ok((session_id, after_seq))
}

fn title_seed(prompt: &str, images: &[ImageAttachment], files: &[AttachmentRef], audio: &[AudioAttachment]) -> String {
    let title = crate::events::display_title(prompt);
    if !title.is_empty() {
        return title;
    }
    if !audio.is_empty() {
        return "Voice message".to_owned();
    }
    if let Some(img) = images.first() {
        return format!("Image: {}", img.name);
    }
    files
        .first()
        .map(|file| format!("File: {}", file.name))
        .unwrap_or_else(|| "Image".to_owned())
}

async fn dispatch_turn<H: Host>(
    host: &H,
    request: &RunTurnReq,
    after_seq: u64,
) -> Result<UiActionRes, HostError> {
    let session_id = &request.session_id;
    let result = runtime::turn_call::<Value>(host, session_id, "run_turn", request).await;
    match result {
        Ok(turn) => Ok(done(turn)),
        Err(error) if runtime::turn_rejected(&error) => Ok(failure(error)),
        Err(error) => Ok(turn_failure(host, session_id, after_seq, error).await),
    }
}

async fn turn_failure<H: Host>(
    host: &H,
    session_id: &str,
    after_seq: u64,
    error: HostError,
) -> UiActionRes {
    let req = GetEventsReq {
        session_id: session_id.to_owned(),
        after_seq,
        limit: None,
    };
    let history =
        call_json::<_, _, GetEventsRes>(host, services::SESSION, "get_events", &req).await;
    let recorded = history.as_ref().ok().is_some_and(|res| {
        res.events
            .iter()
            .any(|ev| ev.seq > after_seq && ev.kind != "error")
    });
    let latest = history
        .as_ref()
        .ok()
        .and_then(|res| res.events.last())
        .filter(|ev| ev.seq > after_seq)
        .map(|ev| ev.kind.as_str());
    if latest == Some("cancelled") {
        return done(json!({"session_id": session_id, "cancelled": true}));
    }
    let mut response = failure(error);
    if latest != Some("error") {
        let append = AppendEventReq {
            session_id: session_id.to_owned(),
            kind: "error".to_owned(),
            payload: json!({ "role": "system", "content": response.message }),
        };
        if call_void(host, services::SESSION, "append_event", &append)
            .await
            .is_err()
        {
            if recorded {
                response.data = json!({"session_id": session_id, "prompt_recorded": true});
            }
            return response;
        }
    }
    if recorded {
        return done(json!({
            "session_id": session_id,
            "failed": true,
            "prompt_recorded": true,
        }));
    }
    response.message = None;
    response
}

pub(super) async fn followup_action<H: Host>(
    host: &H,
    request: &nacho_contracts::ui::UiActionReq,
) -> Result<UiActionRes, HostError> {
    let payload = &request.payload;
    let is_reorder = request.action_id == "followup_reorder";
    let session_payload = if is_reorder { &payload["target"] } else { payload };
    let has_target = !is_reorder || session_payload["session_id"].as_str().is_some();
    let Some(session_id) = (if has_target {
        action_session(host, session_payload).await?
    } else {
        None
    }) else {
        return Ok(failed(
            "Return to the original thread to update this queue.".into(),
        ));
    };
    let op = match request.action_id.as_str() {
        "followup_edit" => {
            return edit_followup(host, &session_id, required_field(payload, "id")?).await;
        }
        "followup_remove" => FollowUpOp::Remove {
            id: required_field(payload, "id")?,
        },
        "followup_clear" => FollowUpOp::Clear,
        "followup_set_mode" => FollowUpOp::SetMode {
            id: required_field(payload, "id")?,
            mode: serde_json::from_value(
                payload
                    .get("mode")
                    .cloned()
                    .ok_or_else(|| HostError::new("invalid_request", "missing mode"))?,
            )
            .map_err(|error| HostError::new("invalid_request", error.to_string()))?,
        },
        "followup_set_paused" => FollowUpOp::SetPaused {
            paused: payload["paused"].as_bool().unwrap_or(false),
        },
        "followup_move_up" => {
            let id = required_field(payload, "id")?;
            return move_followup(host, &session_id, &id, true).await;
        }
        "followup_move_down" => {
            let id = required_field(payload, "id")?;
            return move_followup(host, &session_id, &id, false).await;
        }
        "followup_reorder" => {
            let dragged = required_field(&payload["dragged"], "id")?;
            let target = required_field(&payload["target"], "id")?;
            return reorder_followup(host, &session_id, &dragged, &target).await;
        }
        _ => return Ok(failed("unsupported follow-up action".to_owned())),
    };
    apply_followup(host, &session_id, op).await
}

async fn edit_followup(
    host: &impl Host,
    session_id: &str,
    id: String,
) -> Result<UiActionRes, HostError> {
    let request = FollowUpApplyReq {
        session_id: session_id.to_owned(),
        op: FollowUpOp::Take { id },
    };
    let result =
        runtime::turn_call::<FollowUpApplyRes>(host, session_id, "followups_apply", &request).await;
    state::emit_updated(host).await?;
    Ok(match result {
        Err(error) => failure(error),
        Ok(result) => match result.removed {
            Some(item) => done(json!({
                "session_id": session_id, "item_id": item.id,
                "composer_draft": {
                    "field_id": "prompt", "text": item.content,
                    "images": item.images, "attachments": item.attachments, "audio": item.audio,
                }
            })),
            None => failed("Queued message unavailable.".into()),
        },
    })
}

async fn action_session(host: &impl Host, payload: &Value) -> Result<Option<String>, HostError> {
    let selected = state::load(host).await?.selected_session_id;
    let target = payload["session_id"].as_str();
    Ok(selected.filter(|id| target.is_none_or(|target| id == target)))
}

fn required_field(payload: &Value, key: &str) -> Result<String, HostError> {
    state::payload_string(payload, key)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| HostError::new("invalid_request", format!("missing {key}")))
}

async fn read_movable_followups<H: Host>(
    host: &H,
    session_id: &str,
) -> Result<Vec<nacho_contracts::agent::FollowUpItem>, HostError> {
    let mut list: FollowUpListRes = runtime::turn_call(
        host,
        session_id,
        "followups_read",
        &FollowUpListReq {
            session_id: session_id.to_owned(),
        },
    )
    .await?;
    list.items
        .retain(|item| item.delivery != FollowUpDelivery::Sending);
    Ok(list.items)
}

async fn move_followup<H: Host>(
    host: &H,
    session_id: &str,
    id: &str,
    up: bool,
) -> Result<UiActionRes, HostError> {
    let items = read_movable_followups(host, session_id).await?;
    let Some(index) = items.iter().position(|item| item.id == id) else {
        return Ok(failed("follow-up is no longer queued".to_owned()));
    };
    if (up && index == 0) || (!up && index + 1 >= items.len()) {
        return Ok(done(json!({ "session_id": session_id })));
    }
    let before_id = if up {
        Some(items[index - 1].id.clone())
    } else {
        items.get(index + 2).map(|item| item.id.clone())
    };
    apply_followup(
        host,
        session_id,
        FollowUpOp::Move {
            id: id.to_owned(),
            before_id,
        },
    )
    .await
}

async fn reorder_followup<H: Host>(
    host: &H,
    session_id: &str,
    dragged_id: &str,
    target_id: &str,
) -> Result<UiActionRes, HostError> {
    let items = read_movable_followups(host, session_id).await?;
    let Some(from) = items.iter().position(|item| item.id == dragged_id) else {
        return Ok(failed("follow-up is no longer queued".to_owned()));
    };
    let Some(to) = items.iter().position(|item| item.id == target_id) else {
        return Ok(failed("follow-up is no longer queued".to_owned()));
    };
    if from == to {
        return Ok(done(json!({ "session_id": session_id })));
    }
    let before_id = if from > to {
        Some(items[to].id.clone())
    } else {
        items.get(to + 1).map(|item| item.id.clone())
    };
    apply_followup(
        host,
        session_id,
        FollowUpOp::Move {
            id: dragged_id.to_owned(),
            before_id,
        },
    )
    .await
}

async fn apply_followup<H: Host>(
    host: &H,
    session_id: &str,
    op: FollowUpOp,
) -> Result<UiActionRes, HostError> {
    let request = FollowUpApplyReq {
        session_id: session_id.to_owned(),
        op,
    };
    let staged = pending::followups::stage(host, &request).await;
    let result =
        runtime::turn_call::<FollowUpApplyRes>(host, session_id, "followups_apply", &request).await;
    if let Some(key) = staged {
        pending::followups::clear(host, key).await;
    }
    let response = match result {
        Ok(result) => done(encode(&result)?),
        Err(error) => failure(error),
    };
    let mut studio = state::load(host).await?;
    if studio.selected_session_id.as_deref() == Some(session_id)
        && studio.status_banner != response.message
    {
        studio.status_banner.clone_from(&response.message);
        state::save(host, &studio).await?;
    }
    state::emit_updated(host).await?;
    Ok(response)
}

async fn prepare_session<H: Host>(
    host: &H,
    studio: &mut StudioState,
    prompt: &str,
    title_request: Option<&str>,
    resolved: &providers::Resolved,
) -> Result<String, HostError> {
    if let Some(id) = &studio.selected_session_id {
        return Ok(id.clone());
    }
    let state = providers::get_state(host).await;
    if !state.ready
        || state.active_provider_id.is_empty()
        || state.active_model != resolved.config.model
    {
        return Err(HostError::new(
            "model_changed",
            "Model selection changed. Review it and send again.",
        ));
    }
    let selection = new_thread_runtime(host).await?;
    let session_id = create_session(host, prompt).await?;
    if let Some(content) = title_request {
        let _ = host
            .emit(
                topics::THREAD_TITLE_REQUEST,
                json!({"session_id": &session_id, "content": content}),
            )
            .await;
    }
    let thread_model = providers::ThreadModel {
        provider_id: state.active_provider_id.clone(),
        model: resolved.config.model.clone(),
        reasoning_effort: resolved.config.reasoning_effort,
        reasoning_effort_value: resolved.config.reasoning_effort_value.clone(),
        service_tier: resolved.config.service_tier.clone(),
    };
    providers::save_thread_model(host, &session_id, &thread_model).await?;
    studio.selected_session_id = Some(session_id.clone());
    studio.drawer = "closed".into();
    studio.selected_file = None;
    bind_project(host, &session_id, &selection).await?;
    bind_runtime(host, &session_id, selection).await?;
    Ok(session_id)
}

async fn report_prompt_error<H: Host>(
    host: &H,
    studio: &mut StudioState,
    message: String,
) -> Result<UiActionRes, HostError> {
    studio.status_banner = Some(message.clone());
    state::save(host, studio).await?;
    state::emit_updated(host).await?;
    Ok(failed(message))
}

async fn finish_handled_command<H: Host>(
    host: &H,
    studio: &mut StudioState,
    session_id: String,
    banner: Option<String>,
) -> Result<UiActionRes, HostError> {
    studio.status_banner = banner;
    state::save(host, studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": session_id })))
}

async fn needs_provider<H: Host>(host: &H) -> Result<UiActionRes, HostError> {
    update(host, |studio| {
        studio.status_banner = Some(crate::chat::SETUP_MESSAGE.into());
        studio.active_view = "settings".into();
        studio.settings_tab = "agents".into();
        studio.preferences.remove("focus");
    })
    .await?;
    Ok(UiActionRes {
        ok: false,
        message: None,
        data: Value::Null,
    })
}

pub(super) async fn stop_turn<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(session_id) = action_session(host, payload).await? else {
        return Ok(failed("Return to the original thread to stop it.".into()));
    };
    let request = CancelTurnReq { session_id };
    let result =
        runtime::turn_call::<Value>(host, &request.session_id, "cancel_turn", &request).await;
    if let Err(error) = result {
        return Ok(failure(error));
    }
    state::emit_updated(host).await?;
    Ok(done(Value::Null))
}

pub(super) async fn fork_session<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let mut studio = state::load(host).await?;
    let Some(source) = studio.selected_session_id.clone() else {
        return Ok(failed("no session selected".to_owned()));
    };
    let sessions = sessions(host).await;
    let title = sessions
        .iter()
        .find(|session| session.id == source)
        .map_or_else(|| "Thread".to_owned(), |session| session.title.clone());
    let up_to_seq = payload.get("up_to_seq").and_then(Value::as_u64);
    let id = random_id("fork")?;
    let choice = providers::load_thread_model(host, &source).await?;
    let request = ForkSessionReq {
        source_session_id: source,
        new_session_id: id.clone(),
        title: format!("Fork of {title}"),
        up_to_seq,
    };
    let _: SessionMeta = call_json(host, services::SESSION, "fork_session", &request).await?;
    if let Some(choice) = choice {
        providers::save_thread_model(host, &id, &choice).await?;
    }
    studio.selected_session_id = Some(id.clone());
    studio.active_view = state::CHAT.to_owned();
    state::save(host, &studio).await?;
    state::emit_updated(host).await?;
    Ok(done(json!({ "session_id": id })))
}

pub(super) async fn open_file<H: Host>(
    host: &H,
    payload: &Value,
) -> Result<UiActionRes, HostError> {
    let Some(path) = state::payload_string(payload, "path") else {
        return Ok(failed("missing path".to_owned()));
    };
    update(host, |studio| {
        studio.preferences.remove("focus");
        studio.selected_file = Some(path.clone());
        studio.drawer = "files".to_owned();
        studio.active_view = state::CHAT.to_owned();
    })
    .await?;
    Ok(done(json!({ "path": path })))
}

fn random_id(prefix: &str) -> Result<String, HostError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|error| HostError::new("random_id", error.to_string()))?;
    Ok(format!("{prefix}-{:032x}", u128::from_be_bytes(bytes)))
}

async fn create_session<H: Host>(host: &H, prompt: &str) -> Result<String, HostError> {
    let id = random_id("thread")?;
    let request = CreateSessionReq {
        zone_id: Some(selected_zone(host).await?),
        id: id.clone(),
        title: title_from(prompt),
    };
    let _: SessionMeta = call_json(host, services::SESSION, "create_session", &request).await?;
    Ok(id)
}

async fn selected_zone(host: &impl Host) -> Result<String, HostError> {
    use nacho_contracts::permissions::{ListZonesRes, ROOT_ZONE_ID};
    let saved = host
        .call(
            services::STORAGE,
            "kv_get",
            json!({"namespace":"ui_state","key":"sidebar_ui"}),
        )
        .await?;
    if let Some(id) = saved["value"]["zone_filter"].as_str() {
        let list: ListZonesRes =
            call_json(host, services::PERMISSIONS, "list_zones", &Value::Null).await?;
        if list.zones.iter().any(|z| z.zone_id == id) {
            return Ok(id.to_owned());
        }
    }
    Ok(ROOT_ZONE_ID.into())
}

fn title_from(prompt: &str) -> String {
    let single: String = prompt.split_whitespace().collect::<Vec<&str>>().join(" ");
    let title: String = single.chars().take(40).collect();
    if title.is_empty() {
        "New Thread".to_owned()
    } else {
        title
    }
}

async fn sessions<H: Host>(host: &H) -> Vec<SessionMeta> {
    call_json::<_, _, ListSessionsRes>(host, services::SESSION, "list_sessions", &Value::Null)
        .await
        .map_or_else(|_| Vec::new(), |response| response.sessions)
}

struct ThreadSelection {
    project_id: String,
    runtime_id: String,
    remote_only: bool,
}

async fn new_thread_runtime(host: &impl Host) -> Result<ThreadSelection, HostError> {
    let project = projects::load(host, None).await.active;
    if project.as_ref().is_some_and(projects::is_unavailable) {
        return Err(HostError::new(
            "workspace_unavailable",
            "This workspace is only available on another device. Choose another workspace.",
        ));
    }
    let remote_only = project.as_ref().is_some_and(projects::is_repo_only);
    let list = runtime::list(host).await;
    let target = runtime::select_for_project(&list, project.as_ref())
        .filter(|target| {
            !remote_only || target.readiness == nacho_contracts::runtime::RuntimeReadiness::Ready
        })
        .ok_or_else(|| {
            HostError::new(
                "workspace_unavailable",
                "Remote runtime required. Connect a compatible runtime or choose a local folder.",
            )
        })?;
    Ok(ThreadSelection {
        remote_only,
        project_id: project.map(|project| project.id).unwrap_or_default(),
        runtime_id: target.id,
    })
}

async fn bind_project(
    host: &impl Host,
    session_id: &str,
    selection: &ThreadSelection,
) -> Result<(), HostError> {
    let request = json!({ "session_id": session_id, "project_id": selection.project_id });
    let result = call_json::<_, _, Value>(host, services::PROJECTS, "bind_session", &request).await;
    if selection.remote_only {
        result?;
    }
    Ok(())
}

async fn bind_runtime(
    host: &impl Host,
    session_id: &str,
    selection: ThreadSelection,
) -> Result<(), HostError> {
    let request = SetThreadRuntimeReq {
        session_id: session_id.to_owned(),
        runtime_id: selection.runtime_id,
    };
    call_json::<_, _, Value>(host, services::RUNTIMES, "set_thread_runtime", &request).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostFuture;
    use std::future::Future;
    use std::sync::Mutex;
    use std::task::{Context, Poll, Waker};

    struct TurnFailureHost {
        events: Vec<Value>,
        fail_append: bool,
        appended: Mutex<Vec<Value>>,
        #[cfg(not(target_os = "wasi"))]
        cache: crate::chat::EventsCache,
    }

    impl TurnFailureHost {
        fn new(events: Vec<Value>, fail_append: bool) -> Self {
            Self {
                events,
                fail_append,
                appended: Mutex::new(Vec::new()),
                #[cfg(not(target_os = "wasi"))]
                cache: Default::default(),
            }
        }
    }

    impl Host for TurnFailureHost {
        #[cfg(not(target_os = "wasi"))]
        fn events_cache(&self) -> &crate::chat::EventsCache {
            &self.cache
        }

        fn call<'a>(
            &'a self,
            service: &'a str,
            method: &'a str,
            input: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            Box::pin(async move {
                match (service, method) {
                    (services::SESSION, "get_events") => Ok(json!({ "events": self.events })),
                    (services::SESSION, "append_event") => {
                        if self.fail_append {
                            return Err(HostError::new("storage", "disk full"));
                        }
                        self.appended.lock().unwrap().push(input);
                        Ok(json!({ "ok": true }))
                    }
                    _ => Err(HostError::new("unexpected", method)),
                }
            })
        }

        fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn ready<F: Future>(task: F) -> F::Output {
        let mut task = std::pin::pin!(task);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = task.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    #[test]
    fn turn_failure_consumes_draft_once_prompt_was_recorded() {
        let host = TurnFailureHost::new(
            vec![
                json!({"seq": 4, "session_id": "s1", "kind": "user_message", "payload": {"content": "hello"}}),
                json!({"seq": 5, "session_id": "s1", "kind": "error", "payload": {"content": "connection reset"}}),
            ],
            false,
        );
        let res = ready(turn_failure(
            &host,
            "s1",
            3,
            HostError::new("http", "connection reset"),
        ));
        assert!(res.ok);
        assert_eq!(res.data["prompt_recorded"], true);
        assert_eq!(res.data["failed"], true);
        assert!(host.appended.lock().unwrap().is_empty());
    }

    #[test]
    fn turn_failure_keeps_draft_when_prompt_never_recorded() {
        let host = TurnFailureHost::new(
            vec![json!({"seq": 4, "session_id": "s1", "kind": "error", "payload": {"content": "offline"}})],
            false,
        );
        let res = ready(turn_failure(
            &host,
            "s1",
            3,
            HostError::new("http", "offline"),
        ));
        assert!(!res.ok);
        assert_ne!(res.data["prompt_recorded"], true);
    }

    #[test]
    fn turn_failure_marks_prompt_recorded_even_when_error_append_fails() {
        let host = TurnFailureHost::new(
            vec![json!({"seq": 4, "session_id": "s1", "kind": "user_message", "payload": {"content": "hello"}})],
            true,
        );
        let res = ready(turn_failure(
            &host,
            "s1",
            3,
            HostError::new("http", "connection reset"),
        ));
        assert!(!res.ok);
        assert_eq!(res.data["prompt_recorded"], true);
    }
}
