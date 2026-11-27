use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, img, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Textarea;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{Disableable as _, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::UiSlot;

use crate::app::NachoApp;
use crate::state::{CodeExecOutcome, ConnectionStatus, InspectorTab, TimelineItem};
use crate::theme::NachoPalette;
use crate::ui_renderer::render_ui_surface;

const CONTENT_MAX_WIDTH: f32 = 780.0;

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
        .child(render_top_chrome(app, palette, cx))
        .child(render_notice_banner(app, palette))
        .child(render_events_stream(app, palette, cx))
        .child(render_floating_composer(app, palette, cx))
}

fn render_top_chrome(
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
        .unwrap_or("New Thread");

    h_flex()
        .h(px(48.))
        .px_4()
        .items_center()
        .justify_between()
        .gap_3()
        .bg(palette.canvas)
        .border_b_1()
        .border_color(palette.border)
        .child(render_chrome_left(app, title, palette, cx))
        .child(render_chrome_right(app, palette, cx))
}

fn render_chrome_left(
    app: &NachoApp,
    title: &str,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let busy = app.view.busy_label.is_some();
    let has_session = app.view.selected_session_id.is_some();
    h_flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .child(
            Button::new("toggle-sidebar")
                .ghost()
                .compact()
                .with_size(Size::Small)
                .label("◧")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_sidebar(cx);
                })),
        )
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text)
                .truncate()
                .child(title.to_owned()),
        )
        .when(has_session, |el| {
            el.child(
                Button::new("fork-session")
                    .ghost()
                    .compact()
                    .with_size(Size::Small)
                    .disabled(busy)
                    .label("Fork")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.fork_selected_session(cx);
                    })),
            )
        })
}

fn render_chrome_right(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let plugin_count = app.view.active_plugin_count();
    let file_count = app.view.workspace_files.len();
    let dynamic_tabs = app
        .view
        .surfaces_for_slot(|slot| matches!(slot, UiSlot::InspectorTab { .. }));
    let mut pills = vec![
        drawer_pill(
            format!("Plugins · {plugin_count}"),
            InspectorTab::Plugins,
            app,
            palette,
            cx,
        ),
        drawer_pill(
            format!("Files · {file_count}"),
            InspectorTab::Workspace,
            app,
            palette,
            cx,
        ),
    ];
    for surface in dynamic_tabs {
        if let UiSlot::InspectorTab { title } = &surface.slot {
            pills.push(drawer_pill(
                title.clone(),
                InspectorTab::PluginSurface(surface.id.clone()),
                app,
                palette,
                cx,
            ));
        }
    }

    h_flex()
        .items_center()
        .gap_1p5()
        .when_some(app.view.busy_label.as_deref(), |el, label| {
            el.child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_1()
                    .rounded(px(99.))
                    .bg(palette.accent_soft)
                    .child(div().size(px(6.)).rounded(px(99.)).bg(palette.accent))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .child(label.to_owned()),
                    ),
            )
        })
        .children(pills)
}

fn drawer_pill(
    label: String,
    tab: InspectorTab,
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement + use<> {
    let active = app.view.inspector_visible() && app.view.inspector_tab == tab;
    let id = match &tab {
        InspectorTab::Plugins => "top-tab-plugins".to_owned(),
        InspectorTab::Workspace => "top-tab-files".to_owned(),
        InspectorTab::PluginSurface(s) => format!("top-tab-{s}"),
    };
    div()
        .id(SharedString::from(id))
        .px_2p5()
        .py_1()
        .rounded(px(7.))
        .bg(if active { palette.hover } else { palette.canvas })
        .border_1()
        .border_color(if active {
            palette.border
        } else {
            palette.canvas
        })
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(if active { palette.text } else { palette.muted })
        .cursor_pointer()
        .hover(|s| s.bg(palette.hover).text_color(palette.text))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.toggle_or_select_inspector(tab.clone(), cx);
        }))
        .child(label)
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

fn render_events_stream(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let column = v_flex()
        .w_full()
        .max_w(px(CONTENT_MAX_WIDTH))
        .mx_auto()
        .gap_4()
        .children(
            app.view
                .timeline
                .iter()
                .map(|item| render_timeline_item(app, item, palette)),
        )
        .when(app.view.timeline.is_empty(), |el| {
            el.child(render_empty_stage(app, palette, cx))
        });

    div()
        .id("timeline-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .px_6()
        .py_6()
        .child(column)
}

fn render_empty_stage(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    v_flex()
        .items_center()
        .justify_center()
        .gap_4()
        .pt_16()
        .pb_8()
        .child(img(app.logo_image.clone()).size(px(72.)))
        .child(
            v_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child("What should Nacho build?"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child("Hot-swappable plugins · Durable loops · Live malleable UI"),
                ),
        )
        .child(
            h_flex()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .pt_2()
                .child(starter_chip(
                    "Create hello.txt in VFS",
                    "Create hello.txt with a greeting",
                    palette,
                    cx,
                ))
                .child(starter_chip(
                    "Inspect workspace files",
                    "mock:exec:{\"code\":\"write note.md # Nacho\\nls\",\"language\":\"nacho-script\",\"backend\":\"auto\"}",
                    palette,
                    cx,
                ))
                .child(starter_chip(
                    "Run ephemeral WASM script",
                    "mock:exec:{\"code\":\"echo one orange braincell online\",\"language\":\"nacho-script\",\"backend\":\"local_wasm\"}",
                    palette,
                    cx,
                )),
        )
}

fn starter_chip(
    label: &'static str,
    prompt: &'static str,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    div()
        .id(SharedString::from(format!("starter-{label}")))
        .px_3()
        .py_1p5()
        .rounded(px(99.))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .text_xs()
        .text_color(palette.muted)
        .cursor_pointer()
        .hover(|s| s.bg(palette.hover).text_color(palette.text))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.submit_prompt_text(prompt.to_owned(), cx);
        }))
        .child(label)
}

fn render_timeline_item(
    app: &NachoApp,
    item: &TimelineItem,
    palette: NachoPalette,
) -> AnyElement {
    match item {
        TimelineItem::UserPrompt { content, .. } => {
            render_user_bubble(content, palette).into_any_element()
        }
        TimelineItem::AssistantReply { content, .. } => {
            render_assistant_reply(app, content, palette).into_any_element()
        }
        TimelineItem::CodeExec { .. } => render_code_exec_card(item, palette).into_any_element(),
        TimelineItem::SystemError { message, .. } => {
            render_error_card(message, palette).into_any_element()
        }
    }
}

fn render_user_bubble(content: &str, palette: NachoPalette) -> impl IntoElement {
    h_flex().w_full().justify_end().child(
        div()
            .max_w(px(580.))
            .px_4()
            .py_2p5()
            .rounded(px(14.))
            .bg(palette.user_card)
            .border_1()
            .border_color(palette.border)
            .text_sm()
            .text_color(palette.text)
            .child(content.to_owned()),
    )
}

fn render_assistant_reply(
    app: &NachoApp,
    content: &str,
    palette: NachoPalette,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_start()
        .gap_3()
        .py_1()
        .child(img(app.logo_image.clone()).size(px(22.)).flex_shrink_0())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(palette.text)
                .child(content.to_owned()),
        )
}

fn render_code_exec_card(item: &TimelineItem, palette: NachoPalette) -> impl IntoElement {
    let TimelineItem::CodeExec {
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
        .ml(px(34.))
        .gap_2()
        .p_3()
        .rounded(px(palette.radius))
        .bg(palette.card)
        .border_1()
        .border_color(palette.border)
        .child(render_code_exec_header(
            language,
            backend,
            outcome.as_ref(),
            palette,
        ))
        .when(!code.is_empty(), |el| {
            el.child(render_mono_well(code, palette.text, palette))
        })
        .when_some(outcome.as_ref(), |el, out| {
            el.child(render_code_outcome(out, palette))
        })
        .into_any_element()
}

fn render_code_exec_header(
    language: &str,
    backend: &str,
    outcome: Option<&CodeExecOutcome>,
    palette: NachoPalette,
) -> impl IntoElement {
    let dot_color = match outcome {
        None => palette.pending_fg,
        Some(o) if o.exit_code == 0 => palette.active_fg,
        Some(_) => palette.failed_fg,
    };
    h_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(div().size(px(7.)).rounded(px(99.)).bg(dot_color))
                .child(
                    div()
                        .font_family("monospace")
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child("code_exec"),
                )
                .child(subtle_pill(backend, palette.accent, palette.accent_soft))
                .child(subtle_pill(language, palette.muted, palette.panel)),
        )
        .when_some(outcome, |el, out| {
            let (fg, bg) = if out.exit_code == 0 {
                (palette.active_fg, palette.active_bg)
            } else {
                (palette.failed_fg, palette.failed_bg)
            };
            el.child(subtle_pill(&format!("exit {}", out.exit_code), fg, bg))
        })
}

fn render_code_outcome(outcome: &CodeExecOutcome, palette: NachoPalette) -> impl IntoElement {
    v_flex()
        .gap_2()
        .when(!outcome.stdout.is_empty(), |el| {
            el.child(render_mono_well(&outcome.stdout, palette.text, palette))
        })
        .when(!outcome.stderr.is_empty(), |el| {
            el.child(render_mono_well(&outcome.stderr, palette.failed_fg, palette))
        })
        .when(!outcome.files_modified.is_empty(), |el| {
            el.child(
                h_flex()
                    .flex_wrap()
                    .gap_1p5()
                    .items_center()
                    .children(outcome.files_modified.iter().map(|path| {
                        subtle_pill(&format!("+ {path}"), palette.active_fg, palette.active_bg)
                    })),
            )
        })
}

fn render_mono_well(text: &str, fg: gpui::Hsla, palette: NachoPalette) -> impl IntoElement {
    div()
        .p_2p5()
        .rounded(px(7.))
        .bg(palette.code_bg)
        .border_1()
        .border_color(palette.border)
        .font_family("monospace")
        .text_xs()
        .text_color(fg)
        .child(text.to_owned())
}

fn render_error_card(message: &str, palette: NachoPalette) -> impl IntoElement {
    div()
        .ml(px(34.))
        .px_3p5()
        .py_2p5()
        .rounded(px(palette.radius))
        .bg(palette.failed_bg)
        .border_1()
        .border_color(palette.failed_fg)
        .text_xs()
        .text_color(palette.failed_fg)
        .child(message.to_owned())
}

fn render_floating_composer(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    div().w_full().px_6().pb_4().pt_2().child(
        v_flex()
            .w_full()
            .max_w(px(CONTENT_MAX_WIDTH))
            .mx_auto()
            .gap_2()
            .p_3()
            .rounded(px(14.))
            .bg(palette.card)
            .border_1()
            .border_color(palette.border)
            .child(Textarea::new(&app.prompt_input).with_size(Size::Small))
            .child(render_composer_toolbar(app, palette, cx)),
    )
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
            h_flex()
                .items_center()
                .gap_1p5()
                .child(subtle_pill(
                    &format!("{}/{}", app.view.model_provider, app.view.model_name),
                    palette.muted,
                    palette.panel,
                ))
                .child(subtle_pill(
                    app.view.endpoint.label(),
                    palette.muted,
                    palette.panel,
                ))
                .children(actions),
        )
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .when(has_session, |el| {
                    el.child(
                        Button::new("resume-turn")
                            .ghost()
                            .compact()
                            .with_size(Size::Small)
                            .disabled(busy)
                            .label("Resume")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.resume_selected_session(cx);
                            })),
                    )
                })
                .child(
                    Button::new("send-prompt")
                        .primary()
                        .compact()
                        .with_size(Size::Small)
                        .disabled(busy)
                        .label("Send ↵")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send_prompt(window, cx);
                        })),
                ),
        )
}

fn subtle_pill(label: &str, fg: gpui::Hsla, bg: gpui::Hsla) -> impl IntoElement + use<> {
    div()
        .px_2()
        .py_0p5()
        .rounded(px(6.))
        .bg(bg)
        .font_family("monospace")
        .text_xs()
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
