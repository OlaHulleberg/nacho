use std::sync::Arc;
use std::time::Duration;

use gpui::{AnyElement, Context, IntoElement, ParentElement, Styled, Window, div, px};
use nacho_contracts::llm::AudioAttachment;
use nacho_contracts::ui::UiActionTarget;
use nacho_contracts::voice::{VoicePhase, VoiceProgress, VoiceRequest};

use super::{Mode, Session, action, button, capsule};
use crate::app::NachoApp;
use crate::transport::UiTransport;
use crate::ui_renderer::RenderCtx;

#[derive(Clone)]
pub(super) struct Transcription {
    target: UiActionTarget,
    clip: Arc<AudioAttachment>,
    phase: VoicePhase,
}

impl Transcription {
    pub fn new(target: UiActionTarget, clip: AudioAttachment) -> Self {
        Self {
            target,
            clip: Arc::new(clip),
            phase: VoicePhase::Preparing,
        }
    }

    pub fn failed(&self) -> bool {
        matches!(self.phase, VoicePhase::Failed { .. })
    }

    fn label(&self) -> String {
        match &self.phase {
            VoicePhase::Preparing => "Preparing…".into(),
            VoicePhase::Downloading { percent } => format!("Downloading model · {percent}%"),
            VoicePhase::Verifying => "Verifying model…".into(),
            VoicePhase::Transcribing => "Transcribing…".into(),
            VoicePhase::Failed { .. } => "Transcription failed".into(),
            VoicePhase::Complete { .. } => "Done".into(),
        }
    }
}

async fn invoke(
    transport: Arc<UiTransport>,
    target: UiActionTarget,
    req: VoiceRequest,
) -> Result<VoiceProgress, String> {
    let mut action = action("voice-input", target);
    action.payload = serde_json::to_value(req).map_err(|e| e.to_string())?;
    let res = transport
        .dispatch_ui_action(&action)
        .await
        .map_err(|e| e.to_string())?;
    if !res.ok {
        return Err(res
            .message
            .unwrap_or_else(|| "Transcription unavailable.".into()));
    }
    serde_json::from_value(res.data["progress"].clone())
        .map_err(|_| "Unexpected voice response.".into())
}

fn advance(id: &mut Option<String>, response: Result<VoiceProgress, String>) -> VoicePhase {
    match response {
        Ok(progress) => {
            let done = matches!(
                progress.state,
                VoicePhase::Complete { .. } | VoicePhase::Failed { .. }
            );
            *id = (!done).then_some(progress.id);
            progress.state
        }
        Err(message) => VoicePhase::Failed { message },
    }
}

impl NachoApp {
    pub(super) fn transcribe(
        &mut self,
        key: String,
        mut job: Box<Transcription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transport) = self
            .transport
            .clone()
            .filter(|t| matches!(t.as_ref(), UiTransport::InProcess { .. }))
        else {
            self.voice.active = None;
            self.push_toast("Local transcription unavailable.", true, cx);
            return;
        };
        let runtime = self.runtime.clone();
        let target = job.target.clone();
        let clip = job.clip.clone();
        self.voice.generation += 1;
        let generation = self.voice.generation;
        job.phase = VoicePhase::Preparing;
        self.voice.active = Some(Session {
            key,
            mode: Mode::Local(job),
        });
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let mut id = None;
            loop {
                let request = id.clone().map_or_else(
                    || VoiceRequest::Start {
                        clip: (*clip).clone(),
                    },
                    |id| VoiceRequest::Poll { id },
                );
                let response = runtime
                    .spawn(invoke(transport.clone(), target.clone(), request))
                    .await;
                let state = advance(&mut id, response.unwrap_or_else(|e| Err(e.to_string())));
                let poll = this.update_in(cx, |app, window, cx| {
                    app.voice.generation == generation && app.apply_voice(state, window, cx)
                });
                if !matches!(poll, Ok(true)) {
                    if let Some(id) = id {
                        let _ = runtime
                            .spawn(invoke(transport, target, VoiceRequest::Cancel { id }))
                            .await;
                    }
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(300))
                    .await;
            }
        })
        .detach();
    }

    fn apply_voice(
        &mut self,
        phase: VoicePhase,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(Session {
            key,
            mode: Mode::Local(job),
        }) = &mut self.voice.active
        else {
            return false;
        };
        cx.notify();
        match phase {
            VoicePhase::Complete { text } => {
                if let Some(editor) = self.composers.get(key) {
                    editor.update(cx, |state, cx| {
                        let range = state.selected_range();
                        let value = state.value();
                        let input = spaced(&value[..range.start], &text, &value[range.end..]);
                        state.replace(input, window, cx);
                    });
                }
                self.voice.active = None;
                false
            }
            VoicePhase::Failed { message } => {
                job.phase = VoicePhase::Failed {
                    message: message.clone(),
                };
                self.push_toast(message, true, cx);
                false
            }
            phase => {
                job.phase = phase;
                true
            }
        }
    }
}

fn spaced(before: &str, text: &str, after: &str) -> String {
    let left = if !before.is_empty() && !before.ends_with(char::is_whitespace) {
        " "
    } else {
        ""
    };
    let right = if after.starts_with(char::is_alphanumeric) {
        " "
    } else {
        ""
    };
    format!("{left}{}{right}", text.trim())
}

pub(super) fn notice(rctx: &mut RenderCtx<'_, '_>, key: &str) -> Option<AnyElement> {
    let session = rctx.app.voice.active.as_ref().filter(|s| s.key == key)?;
    let Mode::Local(job) = &session.mode else {
        return None;
    };
    let palette = rctx.palette;
    let mut pill = capsule(palette).child(job.label());
    if let VoicePhase::Downloading { percent } = job.phase {
        pill = pill.child(
            div()
                .w(px(58.))
                .h(px(4.))
                .rounded_full()
                .bg(palette.hairline)
                .child(
                    div()
                        .w(px(0.58 * f32::from(percent)))
                        .h(px(4.))
                        .rounded_full()
                        .bg(palette.accent),
                ),
        );
    }
    if job.failed() {
        let retry_key = key.to_owned();
        pill = pill.text_color(palette.failed_fg).child(button(
            rctx,
            format!("retry-{key}"),
            "Retry transcription".into(),
            "refresh-cw",
            move |app, window, cx| app.start_voice(retry_key.clone(), None, window, cx),
        ));
    }
    let cancel = button(
        rctx,
        format!("discard-{key}"),
        "Discard recording".into(),
        "x",
        |app, _, cx| app.stop_voice(false, cx),
    );
    Some(pill.child(cancel).into_any_element())
}

#[test]
fn separates_dictation_without_adding_spaces_before_punctuation() {
    assert_eq!(spaced("hello", " world ", ","), " world");
    assert_eq!(spaced("write ", "some", "code"), "some ");
    assert_eq!(spaced("", "a", ""), "a");
}
