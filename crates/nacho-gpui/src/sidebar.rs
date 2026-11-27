use gpui::{
    Context, FontWeight, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, img, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::Input;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{Disableable as _, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::session::SessionMeta;
use nacho_contracts::ui::UiSlot;

use crate::app::NachoApp;
use crate::state::ConnectionStatus;
use crate::theme::NachoPalette;
use crate::ui_renderer::render_ui_surface;

pub fn render_sidebar(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    v_flex()
        .w(px(app.view.sidebar_width()))
        .h_full()
        .flex_shrink_0()
        .bg(palette.panel)
        .border_r_1()
        .border_color(palette.border)
        .child(render_rail_header(app, palette, cx))
        .child(render_thread_list(app, palette, cx))
        .child(render_sidebar_plugins(app, palette, cx))
        .when(app.view.connection_drawer.is_open(), |el| {
            el.child(render_endpoint_drawer(app, palette, cx))
        })
        .child(render_connection_dock(app, palette, cx))
}

fn render_rail_header(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let busy = app.view.busy_label.is_some();
    h_flex()
        .h(px(48.))
        .px_3()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(img(app.logo_image.clone()).size(px(24.)))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child("Nacho"),
                ),
        )
        .child(
            h_flex()
                .items_center()
                .gap_1()
                .child(
                    Button::new("refresh-all")
                        .ghost()
                        .compact()
                        .with_size(Size::Small)
                        .disabled(busy)
                        .label("↻")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.refresh_all(cx);
                        })),
                )
                .child(
                    Button::new("new-session")
                        .ghost()
                        .compact()
                        .with_size(Size::Small)
                        .disabled(busy)
                        .label("+ New")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.create_new_session(cx);
                        })),
                ),
        )
}

fn render_thread_list(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let selected = app.view.selected_session_id.clone();
    let mut rows = Vec::with_capacity(app.view.sessions.len());
    for session in &app.view.sessions {
        let is_selected = selected.as_deref() == Some(session.id.as_str());
        rows.push(render_thread_row(session, is_selected, palette, cx));
    }
    v_flex()
        .flex_1()
        .min_h_0()
        .child(
            h_flex()
                .px_3()
                .pt_3()
                .pb_1p5()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.muted)
                        .child("Threads"),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(palette.muted)
                        .child(app.view.sessions.len().to_string()),
                ),
        )
        .child(
            div()
                .id("session-list-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px_2()
                .pb_3()
                .flex()
                .flex_col()
                .gap_0p5()
                .children(rows)
                .when(app.view.sessions.is_empty(), |el| {
                    el.child(
                        div()
                            .px_2p5()
                            .py_3()
                            .text_xs()
                            .text_color(palette.muted)
                            .child("No threads yet. Type below or click + New."),
                    )
                }),
        )
}

fn render_thread_row(
    session: &SessionMeta,
    selected: bool,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement + use<> {
    let session_id = session.id.clone();
    let title = if session.title.trim().is_empty() {
        session.id.clone()
    } else {
        session.title.clone()
    };
    let bg = if selected {
        palette.hover
    } else {
        palette.panel
    };

    h_flex()
        .id(SharedString::from(format!("sess-{}", session.id)))
        .items_center()
        .gap_2()
        .px_2()
        .py_2()
        .rounded(px(8.))
        .bg(bg)
        .cursor_pointer()
        .hover(|s| s.bg(palette.hover))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_session(session_id.clone(), cx);
        }))
        .child(
            div()
                .w(px(2.))
                .h(px(22.))
                .rounded(px(99.))
                .bg(if selected {
                    palette.accent
                } else {
                    palette.panel
                }),
        )
        .child(render_thread_row_text(session, title, selected, palette))
}

fn render_thread_row_text(
    session: &SessionMeta,
    title: String,
    selected: bool,
    palette: NachoPalette,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_0p5()
        .child(
            div()
                .text_sm()
                .font_weight(if selected {
                    FontWeight::MEDIUM
                } else {
                    FontWeight::NORMAL
                })
                .text_color(palette.text)
                .truncate()
                .child(title),
        )
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_1p5()
                .child(
                    div()
                        .text_xs()
                        .font_family("monospace")
                        .text_color(palette.muted)
                        .truncate()
                        .child(session.id.clone()),
                )
                .when_some(session.parent_session_id.as_ref(), |el, parent| {
                    el.child(
                        div()
                            .px_1p5()
                            .rounded(px(4.))
                            .bg(palette.card)
                            .text_xs()
                            .text_color(palette.accent)
                            .child(format!("↳ {parent}")),
                    )
                }),
        )
}

fn render_sidebar_plugins(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let surfaces = app
        .view
        .surfaces_for_slot(|slot| matches!(slot, UiSlot::Sidebar));
    if surfaces.is_empty() {
        return div().into_any_element();
    }
    let mut rendered = Vec::with_capacity(surfaces.len());
    for surface in surfaces {
        rendered.push(render_ui_surface(surface, palette, cx));
    }
    v_flex()
        .max_h(px(220.))
        .border_t_1()
        .border_color(palette.border)
        .child(
            div()
                .id("sidebar-plugins-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_2p5()
                .flex()
                .flex_col()
                .gap_2()
                .children(rendered),
        )
        .into_any_element()
}

fn render_endpoint_drawer(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let is_local = app.view.endpoint.is_local();
    v_flex()
        .gap_2()
        .p_3()
        .bg(palette.card)
        .border_t_1()
        .border_color(palette.border)
        .child(render_endpoint_tabs(is_local, palette, cx))
        .child(Input::new(&app.endpoint_input).with_size(Size::Small))
        .when(!is_local, |el| {
            el.child(Input::new(&app.cf_session_input).with_size(Size::Small))
        })
        .child(
            Button::new("connect-endpoint")
                .primary()
                .with_size(Size::Small)
                .label("Connect")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.apply_endpoint_and_refresh(cx);
                })),
        )
}

fn render_endpoint_tabs(
    is_local: bool,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    h_flex()
        .gap_1()
        .p_1()
        .rounded(px(8.))
        .bg(palette.canvas)
        .border_1()
        .border_color(palette.border)
        .child(endpoint_tab_button("Local", is_local, palette, cx))
        .child(endpoint_tab_button("Cloudflare", !is_local, palette, cx))
}

fn endpoint_tab_button(
    label: &'static str,
    active: bool,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let target_local = label == "Local";
    let bg = if active {
        palette.hover
    } else {
        palette.canvas
    };
    let fg = if active { palette.text } else { palette.muted };
    div()
        .id(SharedString::from(format!("ep-{label}")))
        .flex_1()
        .py_1()
        .rounded(px(6.))
        .bg(bg)
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .flex()
        .justify_center()
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.switch_endpoint_mode(target_local, window, cx);
        }))
        .child(label)
}

fn render_connection_dock(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let dock_label = format!(
        "{} · {}",
        app.view.endpoint.label(),
        app.view.connection.label()
    );
    let (dot_fg, _) = status_colors(&app.view.connection, palette);
    let chevron = if app.view.connection_drawer.is_open() { "▾" } else { "▴" };
    let theme_label = app.view.theme_mode.label();

    h_flex()
        .px_2p5()
        .py_2()
        .items_center()
        .justify_between()
        .gap_1p5()
        .border_t_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .id("connection-dock-toggle")
                .flex_1()
                .min_w_0()
                .items_center()
                .justify_between()
                .px_2()
                .py_1p5()
                .rounded(px(7.))
                .cursor_pointer()
                .hover(|s| s.bg(palette.hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_connection_drawer(cx);
                }))
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(div().size(px(7.)).rounded(px(99.)).bg(dot_fg))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(palette.text)
                                .truncate()
                                .child(dock_label),
                        ),
                )
                .child(div().text_xs().text_color(palette.muted).child(chevron)),
        )
        .child(
            Button::new("theme-toggle")
                .ghost()
                .compact()
                .with_size(Size::Small)
                .label(theme_label)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_theme(cx);
                })),
        )
}

fn status_colors(status: &ConnectionStatus, palette: NachoPalette) -> (gpui::Hsla, gpui::Hsla) {
    match status {
        ConnectionStatus::Connected => (palette.active_fg, palette.active_bg),
        ConnectionStatus::Disconnected => (palette.pending_fg, palette.pending_bg),
        ConnectionStatus::Error(_) => (palette.failed_fg, palette.failed_bg),
    }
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
