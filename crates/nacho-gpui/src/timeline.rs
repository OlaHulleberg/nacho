use gpui::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    div, img, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Textarea;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{Disableable as _, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::UiSlot;

use crate::app::NachoApp;
use crate::state::{CodeExecOutcome, ConnectionStatus, TimelineItem};
use crate::theme::NachoPalette;
use crate::ui_renderer::render_ui_surface;

pub fn render_timeline(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .h_full()
        .min_w_0()
        .bg(palette.canvas)
        .child(render_session_header(app, palette, cx))
        .child(render_notice_banner(app, palette))
        .child(render_events_stream(app, palette))
        .child(render_composer(app, palette, cx))
}

fn render_session_header(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let title = app
        .view
        .selected_session_meta()
        .map(|s| {
            if s.title.trim().is_empty() {
                s.id.as_str()
            } else {
                s.title.as_str()
            }
        })
        .unwrap_or("No Session Selected");
    let session_id = app
        .view
        .selected_session_id
        .as_deref()
        .unwrap_or("—");

    h_flex()
        .items_center()
        .justify_between()
        .px_5()
        .py_3()
        .bg(palette.panel)
        .border_b_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .items_center()
                .gap_2p5()
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child(title.to_owned()),
                )
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded(px(6.))
                        .bg(palette.card)
                        .border_1()
                        .border_color(palette.border)
                        .text_xs()
                        .text_color(palette.muted)
                        .child(session_id.to_owned()),
                ),
        )
        .child(render_header_right(app, palette, cx))
}

fn render_header_right(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let busy = app.view.busy_label.is_some();
    let has_session = app.view.selected_session_id.is_some();
    h_flex()
        .items_center()
        .gap_2()
        .when_some(app.view.busy_label.as_deref(), |el, label| {
            el.child(
                div()
                    .px_2p5()
                    .py_1()
                    .rounded(px(6.))
                    .bg(palette.accent_soft)
                    .text_xs()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(palette.accent)
                    .child(label.to_owned()),
            )
        })
        .child(
            Button::new("fork-session")
                .secondary()
                .compact()
                .with_size(Size::Small)
                .disabled(busy || !has_session)
                .label("Fork")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.fork_selected_session(cx);
                })),
        )
        .child(
            div()
                .px_2()
                .py_1()
                .rounded(px(6.))
                .bg(palette.card)
                .text_xs()
                .text_color(palette.muted)
                .child(format!("{} items", app.view.timeline.len())),
        )
}

fn render_notice_banner(app: &NachoApp, palette: NachoPalette) -> impl IntoElement {
    let error_msg = match &app.view.connection {
        ConnectionStatus::Error(err) => Some(err.as_str()),
        _ => None,
    };
    let banner = error_msg.or(app.view.status_notice.as_deref());
    let is_error = error_msg.is_some();

    div().when_some(banner, |el, msg| {
        let (fg, bg) = if is_error {
            (palette.failed_fg, palette.failed_bg)
        } else {
            (palette.accent, palette.accent_soft)
        };
        el.px_5()
            .py_2()
            .bg(bg)
            .border_b_1()
            .border_color(palette.border)
            .text_xs()
            .text_color(fg)
            .child(msg.to_owned())
    })
}

fn render_events_stream(app: &NachoApp, palette: NachoPalette) -> impl IntoElement {
    div()
        .id("timeline-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .p_5()
        .flex()
        .flex_col()
        .gap_3p5()
        .children(
            app.view
                .timeline
                .iter()
                .map(|item| render_timeline_item(item, palette)),
        )
        .when(app.view.timeline.is_empty(), |el| {
            el.child(render_empty_timeline(app, palette))
        })
}

fn render_empty_timeline(app: &NachoApp, palette: NachoPalette) -> impl IntoElement {
    v_flex()
        .items_center()
        .justify_center()
        .gap_3()
        .py_12()
        .px_6()
        .rounded(px(12.))
        .bg(palette.panel)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .size(px(64.))
                .rounded(px(16.))
                .bg(palette.accent_soft)
                .overflow_hidden()
                .child(img(app.logo_image.clone()).size(px(64.))),
        )
        .child(
            div()
                .text_base()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.text)
                .child("Ready to reshape Nacho live"),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child("Send a prompt below or inspect live Cordis plugins & VFS files on the right."),
        )
}

fn render_timeline_item(item: &TimelineItem, palette: NachoPalette) -> gpui::AnyElement {
    match item {
        TimelineItem::UserPrompt { seq, content } => {
            render_message_card(*seq, "USER", content, true, palette).into_any_element()
        }
        TimelineItem::AssistantReply { seq, content } => {
            render_message_card(*seq, "NACHO", content, false, palette).into_any_element()
        }
        TimelineItem::CodeExec { .. } => render_code_exec_card(item, palette).into_any_element(),
        TimelineItem::SystemError { seq, message } => {
            render_error_card(*seq, message, palette).into_any_element()
        }
    }
}

fn render_message_card(
    seq: u64,
    role: &str,
    content: &str,
    is_user: bool,
    palette: NachoPalette,
) -> impl IntoElement {
    let bg = if is_user {
        palette.user_card
    } else {
        palette.panel
    };
    let badge_fg = if is_user {
        palette.accent
    } else {
        palette.active_fg
    };
    let badge_bg = if is_user {
        palette.accent_soft
    } else {
        palette.active_bg
    };

    v_flex()
        .gap_2()
        .p_3p5()
        .rounded(px(10.))
        .bg(bg)
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded(px(5.))
                        .bg(badge_bg)
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(badge_fg)
                        .child(role.to_owned()),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(format!("#{seq}")),
                ),
        )
        .child(
            div()
                .text_sm()
                .text_color(palette.text)
                .child(content.to_owned()),
        )
}

fn render_code_exec_card(item: &TimelineItem, palette: NachoPalette) -> impl IntoElement {
    let TimelineItem::CodeExec {
        seq,
        language,
        backend,
        code,
        outcome,
        ..
    } = item
    else {
        return div().into_any_element();
    };
    v_flex()
        .gap_2p5()
        .p_3p5()
        .rounded(px(10.))
        .bg(palette.panel)
        .border_1()
        .border_color(palette.border)
        .child(render_code_exec_header(
            *seq,
            language,
            backend,
            outcome.as_ref(),
            palette,
        ))
        .when(!code.is_empty(), |el| {
            el.child(
                div()
                    .p_2p5()
                    .rounded(px(7.))
                    .bg(palette.code_bg)
                    .border_1()
                    .border_color(palette.border)
                    .font_family("DejaVu Sans Mono")
                    .text_xs()
                    .text_color(palette.text)
                    .child(code.clone()),
            )
        })
        .when_some(outcome.as_ref(), |el, out| {
            el.child(render_code_outcome(out, palette))
        })
        .into_any_element()
}

fn render_code_exec_header(
    seq: u64,
    language: &str,
    backend: &str,
    outcome: Option<&CodeExecOutcome>,
    palette: NachoPalette,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .justify_between()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded(px(5.))
                        .bg(palette.accent_soft)
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(palette.accent)
                        .child("code_exec"),
                )
                .child(badge_pill(backend, palette.pending_fg, palette.pending_bg))
                .child(badge_pill(language, palette.muted, palette.card)),
        )
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .when_some(outcome, |el, out| {
                    let ok = out.exit_code == 0;
                    let (fg, bg) = if ok {
                        (palette.active_fg, palette.active_bg)
                    } else {
                        (palette.failed_fg, palette.failed_bg)
                    };
                    el.child(badge_pill(&format!("exit {}", out.exit_code), fg, bg))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(format!("#{seq}")),
                ),
        )
}

fn render_code_outcome(outcome: &CodeExecOutcome, palette: NachoPalette) -> impl IntoElement {
    v_flex()
        .gap_2()
        .when(!outcome.stdout.is_empty(), |el| {
            el.child(render_output_block("stdout", &outcome.stdout, palette.text, palette))
        })
        .when(!outcome.stderr.is_empty(), |el| {
            el.child(render_output_block(
                "stderr",
                &outcome.stderr,
                palette.failed_fg,
                palette,
            ))
        })
        .when(!outcome.files_modified.is_empty(), |el| {
            el.child(
                h_flex()
                    .flex_wrap()
                    .gap_1p5()
                    .items_center()
                    .child(div().text_xs().text_color(palette.muted).child("Modified:"))
                    .children(
                        outcome
                            .files_modified
                            .iter()
                            .map(|path| badge_pill(path, palette.active_fg, palette.active_bg)),
                    ),
            )
        })
}

fn render_output_block(
    label: &str,
    text: &str,
    fg: gpui::Hsla,
    palette: NachoPalette,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(div().text_xs().text_color(palette.muted).child(label.to_owned()))
        .child(
            div()
                .p_2p5()
                .rounded(px(7.))
                .bg(palette.code_bg)
                .border_1()
                .border_color(palette.border)
                .font_family("DejaVu Sans Mono")
                .text_xs()
                .text_color(fg)
                .child(text.to_owned()),
        )
}

fn render_error_card(seq: u64, message: &str, palette: NachoPalette) -> impl IntoElement {
    v_flex()
        .gap_1p5()
        .p_3()
        .rounded(px(10.))
        .bg(palette.failed_bg)
        .border_1()
        .border_color(palette.failed_fg)
        .child(
            h_flex()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(palette.failed_fg)
                        .child("ERROR"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child(format!("#{seq}")),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.text)
                .child(message.to_owned()),
        )
}

fn render_composer(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    v_flex()
        .gap_2p5()
        .p_4()
        .bg(palette.panel)
        .border_t_1()
        .border_color(palette.border)
        .child(Textarea::new(&app.prompt_input).with_size(Size::Small))
        .child(render_composer_toolbar(app, palette, cx))
}

fn render_composer_toolbar(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let busy = app.view.busy_label.is_some();
    let has_session = app.view.selected_session_id.is_some();
    let action_surfaces = app
        .view
        .surfaces_for_slot(|slot| matches!(slot, UiSlot::ComposerAction));
    let mut actions: Vec<AnyElement> = Vec::with_capacity(action_surfaces.len());
    for surface in action_surfaces {
        actions.push(render_ui_surface(surface, palette, cx));
    }

    h_flex()
        .items_center()
        .justify_between()
        .flex_wrap()
        .gap_2()
        .child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child(format!(
                    "Model: {}/{}",
                    app.view.model_provider, app.view.model_name
                )),
        )
        .child(
            h_flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .children(actions)
                .child(
                    Button::new("resume-turn")
                        .secondary()
                        .with_size(Size::Small)
                        .disabled(busy || !has_session)
                        .label("Resume")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.resume_selected_session(cx);
                        })),
                )
                .child(
                    Button::new("send-prompt")
                        .primary()
                        .with_size(Size::Small)
                        .disabled(busy)
                        .label("Send")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send_prompt(window, cx);
                        })),
                ),
        )
}

fn badge_pill(label: &str, fg: gpui::Hsla, bg: gpui::Hsla) -> impl IntoElement {
    div()
        .px_2()
        .py_0p5()
        .rounded(px(5.))
        .bg(bg)
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .child(label.to_owned())
}

trait FluentWhen: Sized {
    fn when(self, condition: bool, f: impl FnOnce(Self) -> Self) -> Self {
        if condition { f(self) } else { self }
    }

    fn when_some<T>(self, value: Option<T>, f: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(v) => f(self, v),
            None => self,
        }
    }
}

impl<T> FluentWhen for T {}
