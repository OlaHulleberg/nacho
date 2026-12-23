mod transcription;

use std::collections::HashMap;
use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use gpui::{
    AnyElement, Context, Focusable as _, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::{Icon, h_flex, tooltip::Tooltip};
use nacho_contracts::llm::AudioAttachment;
use nacho_contracts::ui::{UiActionReq, UiActionTarget};
use nacho_contracts::voice::Dictation;
use transcription::Transcription;

use crate::app::NachoApp;
use crate::assets::resolve_icon_path;
use crate::microphone::Capture;
use crate::transport::UiTransport;
use crate::ui_renderer::RenderCtx;

#[derive(Default)]
pub struct Voice {
    pub clips: HashMap<String, Vec<AudioAttachment>>,
    active: Option<Session>,
    generation: u64,
}

struct Session {
    key: String,
    mode: Mode,
}

enum Mode {
    Native(Capture, [f32; 41], Option<Box<UiActionTarget>>),
    Local(Box<Transcription>),
    Dictating(UiActionTarget),
}

impl Voice {
    pub fn busy(&self, key: &str) -> bool {
        self.active.as_ref().is_some_and(|s| s.key == key)
    }

    pub fn has_audio(&self, key: &str) -> bool {
        self.clips.get(key).is_some_and(|clips| !clips.is_empty())
    }

    pub fn inject(
        &self,
        keys: &[String],
        payload: &mut serde_json::Map<String, serde_json::Value>,
    ) {
        let clips: Vec<_> = keys
            .iter()
            .filter_map(|k| self.clips.get(k))
            .flatten()
            .collect();
        if !clips.is_empty() {
            payload.insert("audio".into(), serde_json::json!(clips));
        }
    }

    pub fn cancel_native(&mut self) -> bool {
        if matches!(
            self.active.as_ref().map(|s| &s.mode),
            Some(Mode::Native(..) | Mode::Local(_))
        ) {
            self.active = None;
            return true;
        }
        false
    }

    pub fn action_finished(&mut self, surface: &str, accepted: bool) {
        if !accepted
            && surface == "voice-start"
            && self
                .active
                .as_ref()
                .is_some_and(|s| matches!(s.mode, Mode::Dictating(_)))
        {
            self.active = None;
        }
    }
}

fn action(surface: &str, target: UiActionTarget) -> UiActionReq {
    UiActionReq {
        surface_id: surface.into(),
        service: target.service,
        plugin_id: target.plugin_id,
        action_id: target.action_id,
        payload: target.payload,
    }
}

impl NachoApp {
    pub fn sync_voice(&mut self, cx: &mut Context<Self>) {
        if self
            .voice
            .active
            .as_ref()
            .is_some_and(|s| !self.drafts.active.values().any(|k| k == &s.key))
        {
            self.stop_voice(false, cx);
        }
    }

    fn stop_voice(&mut self, save: bool, cx: &mut Context<Self>) {
        if let Some(session) = self.voice.active.take() {
            match session.mode {
                Mode::Native(ref capture, ..) if save => {
                    capture.finish();
                    self.voice.active = Some(session);
                }
                Mode::Native(..) | Mode::Local(_) => {}
                Mode::Dictating(stop) => self.dispatch_ui_action(action("voice-stop", stop), cx),
            }
        }
        cx.notify();
    }

    fn start_voice(
        &mut self,
        key: String,
        dictation: Option<Dictation>,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = self.voice.active.as_ref() {
            if session.key != key {
                return;
            }
            if let Mode::Local(job) = &session.mode
                && job.failed()
            {
                let retry = job.clone();
                self.transcribe(key, retry, window, cx);
            } else {
                self.stop_voice(true, cx);
            }
            return;
        }
        let target = match dictation {
            Some(Dictation::Interactive { start, stop, .. }) => {
                self.voice.active = Some(Session {
                    key,
                    mode: Mode::Dictating(stop),
                });
                self.dispatch_ui_action(action("voice-start", start), cx);
                return;
            }
            Some(Dictation::Local { transcribe }) => Some(Box::new(transcribe)),
            None => None,
        };
        if target.is_none()
            && self
                .voice
                .clips
                .get(&key)
                .is_some_and(|clips| clips.len() >= 4)
        {
            self.push_toast("Up to four recordings per message.", false, cx);
            return;
        }
        self.record(key, target, window, cx);
    }

    fn record(
        &mut self,
        key: String,
        target: Option<Box<UiActionTarget>>,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        let capture = match Capture::start() {
            Ok(capture) => capture,
            Err(error) => {
                self.push_toast(error, true, cx);
                return;
            }
        };
        self.voice.active = Some(Session {
            key,
            mode: Mode::Native(capture, [0.; 41], target),
        });
        self.voice.generation += 1;
        let generation = self.voice.generation;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let poll = this.update_in(cx, |app, window, cx| {
                    app.voice.generation == generation && app.poll_recording(window, cx)
                });
                if !matches!(poll, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn poll_recording(&mut self, window: &mut gpui::Window, cx: &mut Context<Self>) -> bool {
        let Some(Session {
            key,
            mode: Mode::Native(capture, levels, target),
        }) = &mut self.voice.active
        else {
            return false;
        };
        cx.notify();
        match capture.result.try_recv() {
            Err(TryRecvError::Empty) => {
                levels.rotate_left(1);
                levels[40] = capture.meter.level();
                return true;
            }
            Ok(Ok(clip)) => {
                if let Some(target) = target.take() {
                    let key = key.clone();
                    let job = Transcription::new(*target, clip);
                    self.transcribe(key, Box::new(job), window, cx);
                    return false;
                }
                self.voice.clips.entry(key.clone()).or_default().push(clip);
            }
            result => {
                let reason = result.ok().and_then(Result::err).unwrap_or_default();
                self.push_toast(
                    format!("Couldn't record. Check microphone access. {reason}"),
                    true,
                    cx,
                );
            }
        }
        self.voice.active = None;
        false
    }
}

fn button(
    rctx: &mut RenderCtx<'_, '_>,
    id: String,
    label: String,
    glyph: &str,
    handler: impl Fn(&mut NachoApp, &mut gpui::Window, &mut Context<NachoApp>) + 'static,
) -> AnyElement {
    let palette = rctx.palette;
    let face = if glyph == "loader-circle" {
        crate::render_anim::mount_spinner_leaf(
            rctx,
            format!("spinner-{id}").into(),
            px(15.),
            None,
            palette.muted,
        )
    } else {
        Icon::empty()
            .path(resolve_icon_path(glyph))
            .size(px(if glyph == "mic" { 16. } else { 13. }))
            .into_any_element()
    };
    h_flex()
        .id(SharedString::from(id))
        .role(gpui::Role::Button)
        .aria_label(SharedString::from(label.clone()))
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(px(if glyph == "x" {
            24.
        } else {
            crate::render_controls::BUTTON_SIZE
        }))
        .rounded_full()
        .text_color(palette.muted)
        .hover(move |s| s.bg(palette.hover).text_color(palette.text))
        .active(move |s| s.bg(palette.pressed))
        .cursor_pointer()
        .child(face)
        .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
        .on_click(rctx.cx.listener(move |app, _, window, cx| {
            cx.stop_propagation();
            handler(app, window, cx);
        }))
        .into_any_element()
}

pub fn control(
    rctx: &mut RenderCtx<'_, '_>,
    key: &str,
    supports_audio: bool,
    dictation: Option<&Dictation>,
) -> Option<AnyElement> {
    let transport = rctx.app.transport()?;
    let dictation = dictation
        .filter(|_| matches!(transport.as_ref(), UiTransport::InProcess { .. }))
        .cloned();
    let active = rctx.app.voice.active.as_ref().filter(|s| s.key == key);
    let (label, glyph) = match active.map(|s| &s.mode) {
        Some(Mode::Local(job)) if job.failed() => ("Retry transcription".into(), "mic"),
        Some(Mode::Local(_)) => ("Cancel transcription".into(), "loader-circle"),
        Some(Mode::Dictating(_)) => ("Finish dictation".into(), "square"),
        Some(Mode::Native(..)) => ("Stop recording · Esc to discard".into(), "square"),
        None => match dictation.as_ref() {
            Some(Dictation::Interactive { label, .. }) => (format!("Dictate with {label}"), "mic"),
            Some(Dictation::Local { .. }) => ("Dictate locally".into(), "mic"),
            None if supports_audio => ("Record audio".into(), "mic"),
            None => return None,
        },
    };
    let key = key.to_owned();
    Some(button(
        rctx,
        format!("mic-{key}"),
        label,
        glyph,
        move |app, window, cx| {
            if let Some(editor) = app.composers.get(&key) {
                editor.focus_handle(cx).focus(window, cx);
            }
            app.start_voice(key.clone(), dictation.clone(), window, cx);
        },
    ))
}

fn capsule(palette: crate::theme::NachoPalette) -> gpui::Div {
    h_flex()
        .items_center()
        .gap_1p5()
        .h(px(30.))
        .pl_3()
        .pr_1()
        .rounded_full()
        .bg(palette.control)
        .border_1()
        .border_color(palette.hairline)
        .text_color(palette.text)
        .text_size(px(12.))
}

fn waveform(levels: &[f32], reduced: bool, palette: crate::theme::NachoPalette) -> gpui::Div {
    let mut wave = h_flex().items_center().gap(px(2.));
    for (i, &level) in levels.iter().enumerate() {
        let taper = (1. - (i as f32 / 20. - 1.).abs()).sqrt();
        let height = if reduced {
            7.
        } else {
            2. + level * 19. * (0.33 + taper * 0.67)
        };
        wave = wave.child(
            div()
                .w(px(2.))
                .h(px(height))
                .rounded_full()
                .bg(palette.text)
                .opacity((0.28 + 0.72 * level) * taper.min(0.5) * 2.),
        );
    }
    wave
}

pub fn tray(rctx: &mut RenderCtx<'_, '_>, key: &str) -> Option<AnyElement> {
    let palette = rctx.palette;
    let mut row = h_flex().flex_wrap().gap_1p5().items_center();
    let clips: Vec<_> = rctx
        .app
        .voice
        .clips
        .get(key)
        .into_iter()
        .flatten()
        .map(|clip| (clip.id.clone(), clip.name.clone()))
        .collect();
    let empty = clips.is_empty();
    for (id, name) in clips {
        let key = key.to_owned();
        let remove = button(
            rctx,
            format!("remove-{id}"),
            "Remove recording".into(),
            "x",
            move |app, _, cx| {
                if let Some(clips) = app.voice.clips.get_mut(&key) {
                    clips.retain(|c| c.id != id);
                }
                cx.notify();
            },
        );
        row = row.child(
            capsule(palette)
                .child(Icon::empty().path(resolve_icon_path("mic")).size(px(14.)))
                .child(name)
                .child(remove),
        );
    }
    if let Some(session) = &rctx.app.voice.active
        && session.key == key
        && let Mode::Native(capture, levels, _) = &session.mode
    {
        let seconds = capture.meter.seconds();
        let reduced = rctx.cx.reduce_motion();
        let wave = waveform(levels, reduced, palette);
        let cancel = button(
            rctx,
            format!("discard-{key}"),
            "Discard recording".into(),
            "x",
            |app, _, cx| app.stop_voice(false, cx),
        );
        row = row.justify_center().child(
            capsule(palette)
                .child(div().size(px(6.)).rounded_full().bg(palette.failed_fg))
                .child(wave)
                .child(format!("{}:{:02}", seconds / 60, seconds % 60))
                .child(cancel),
        );
    } else if let Some(notice) = transcription::notice(rctx, key) {
        row = row.justify_center().child(notice);
    } else if empty {
        return None;
    }
    Some(row.into_any_element())
}
