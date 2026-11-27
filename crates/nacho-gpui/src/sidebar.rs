use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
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
        .child(render_brand_header(app, palette, cx))
        .child(render_endpoint_box(app, palette, cx))
        .child(render_session_actions(app, palette, cx))
        .child(render_session_list(app, palette, cx))
        .child(render_sidebar_plugins(app, palette, cx))
}

fn render_brand_header(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let theme_label = app.view.theme_mode.label();
    v_flex()
        .gap_2p5()
        .p_3p5()
        .border_b_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(render_brand_identity(app, palette))
                .child(
                    Button::new("theme-toggle")
                        .ghost()
                        .compact()
                        .with_size(Size::Small)
                        .label(theme_label)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_theme(cx);
                        })),
                ),
        )
        .child(render_status_pill(app, palette))
}

fn render_brand_identity(app: &NachoApp, palette: NachoPalette) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2p5()
        .child(
            div()
                .size(px(36.))
                .rounded(px(10.))
                .bg(palette.accent_soft)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .flex_shrink_0()
                .child(img(app.logo_image.clone()).size(px(36.))),
        )
        .child(
            v_flex()
                .child(
                    div()
                        .text_base()
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(palette.text)
                        .child("Nacho"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .child("Malleable Agent"),
                ),
        )
}

fn render_status_pill(app: &NachoApp, palette: NachoPalette) -> impl IntoElement {
    let status = &app.view.connection;
    let (status_fg, status_bg) = status_colors(status, palette);
    h_flex()
        .items_center()
        .justify_between()
        .px_2p5()
        .py_1()
        .rounded(px(8.))
        .bg(status_bg)
        .child(
            h_flex()
                .items_center()
                .gap_1p5()
                .child(div().size(px(7.)).rounded(px(99.)).bg(status_fg))
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(status_fg)
                        .child(status.label().to_owned()),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child(app.view.endpoint.label()),
        )
}

fn render_endpoint_box(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let is_local = app.view.endpoint.is_local();
    v_flex()
        .gap_2()
        .p_3()
        .border_b_1()
        .border_color(palette.border)
        .child(render_endpoint_tabs(is_local, palette, cx))
        .child(Input::new(&app.endpoint_input).with_size(Size::Small))
        .when(!is_local, |el| {
            el.child(Input::new(&app.cf_session_input).with_size(Size::Small))
        })
        .child(
            Button::new("connect-endpoint")
                .secondary()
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
        palette.accent
    } else {
        palette.canvas
    };
    let fg = if active {
        palette.accent_ink
    } else {
        palette.muted
    };
    div()
        .id(SharedString::from(format!("ep-{label}")))
        .flex_1()
        .py_1()
        .rounded(px(6.))
        .bg(bg)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .flex()
        .justify_center()
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, window, cx| {
            this.switch_endpoint_mode(target_local, window, cx);
        }))
        .child(label)
}

fn render_session_actions(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let busy = app.view.busy_label.is_some();
    h_flex()
        .gap_2()
        .px_3()
        .py_2p5()
        .border_b_1()
        .border_color(palette.border)
        .child(
            div().flex_1().child(
                Button::new("new-session")
                    .primary()
                    .with_size(Size::Small)
                    .disabled(busy)
                    .label("New Session")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.create_new_session(cx);
                    })),
            ),
        )
        .child(
            Button::new("refresh-all")
                .secondary()
                .with_size(Size::Small)
                .disabled(busy)
                .label("Refresh")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_all(cx);
                })),
        )
}

fn render_session_list(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let selected = app.view.selected_session_id.clone();
    let mut rows = Vec::with_capacity(app.view.sessions.len());
    for session in &app.view.sessions {
        let is_selected = selected.as_deref() == Some(session.id.as_str());
        rows.push(render_session_row(session, is_selected, palette, cx));
    }
    v_flex()
        .flex_1()
        .min_h_0()
        .child(
            div()
                .px_3()
                .pt_2p5()
                .pb_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.muted)
                .child(format!("SESSIONS ({})", app.view.sessions.len())),
        )
        .child(
            div()
                .id("session-list-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .px_2p5()
                .pb_3()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(rows)
                .when(app.view.sessions.is_empty(), |el| {
                    el.child(
                        div()
                            .p_3()
                            .rounded(px(8.))
                            .bg(palette.card)
                            .border_1()
                            .border_color(palette.border)
                            .text_xs()
                            .text_color(palette.muted)
                            .child("No sessions yet. Click New Session or Connect."),
                    )
                }),
        )
}

fn render_session_row(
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
        palette.accent_soft
    } else {
        palette.panel
    };
    let border = if selected {
        palette.accent
    } else {
        palette.border
    };

    div()
        .id(SharedString::from(format!("sess-{}", session.id)))
        .p_2p5()
        .rounded(px(8.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .cursor_pointer()
        .hover(|s| s.bg(palette.card))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.select_session(session_id.clone(), cx);
        }))
        .child(render_session_row_content(session, title, palette))
}

fn render_session_row_content(
    session: &SessionMeta,
    title: String,
    palette: NachoPalette,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(palette.text)
                .truncate()
                .child(title),
        )
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.muted)
                        .truncate()
                        .child(session.id.clone()),
                )
                .when_some(session.parent_session_id.as_ref(), |el, parent| {
                    el.child(
                        div()
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(4.))
                            .bg(palette.card)
                            .text_xs()
                            .text_color(palette.accent)
                            .child(format!("fork:{parent}")),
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
        .max_h(px(260.))
        .border_t_1()
        .border_color(palette.border)
        .child(
            div()
                .px_3()
                .pt_2()
                .pb_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(palette.muted)
                .child("PLUGINS"),
        )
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
