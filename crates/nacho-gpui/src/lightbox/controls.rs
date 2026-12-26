use gpui::{
    AnyElement, Context, Div, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, div, px,
};
use gpui_component::{Icon, h_flex, tooltip::Tooltip};

use super::{LightboxState, input::Command, viewport::MAX_SCALE};
use crate::{
    app::NachoApp,
    assets::resolve_icon_path,
    media::{LightboxEntry, format_bytes},
    theme::{NachoPalette, ui_mono, ui_sans},
};

fn chrome(cx: &mut Context<NachoApp>) -> Div {
    h_flex()
        .items_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| this.cancel_lightbox_gesture(cx)),
        )
}

impl LightboxState {
    pub(super) fn controls(
        &self,
        entry: &LightboxEntry,
        palette: NachoPalette,
        cx: &mut Context<NachoApp>,
    ) -> Vec<AnyElement> {
        let opacity = if self.viewport.dragging() { 0.35 } else { 1. };
        let mut elements = vec![
            self.metadata(entry, palette, cx)
                .opacity(opacity)
                .into_any_element(),
            div()
                .absolute()
                .top(px(20.))
                .right(px(20.))
                .opacity(opacity)
                .child(self.button(Command::Close, palette, cx))
                .into_any_element(),
        ];
        if self.images.len() > 1 {
            for command in [Command::Previous, Command::Next] {
                let side = div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .opacity(opacity);
                let side = if matches!(command, Command::Previous) {
                    side.left(px(12.))
                } else {
                    side.right(px(12.))
                };
                elements.push(
                    side.child(self.button(command, palette, cx))
                        .into_any_element(),
                );
            }
        }
        elements.push(
            div()
                .absolute()
                .bottom(px(20.))
                .w_full()
                .flex()
                .justify_center()
                .opacity(opacity)
                .child(self.hud(palette, cx))
                .into_any_element(),
        );
        elements
    }

    fn metadata(
        &self,
        entry: &LightboxEntry,
        palette: NachoPalette,
        cx: &mut Context<NachoApp>,
    ) -> Div {
        let mut details = String::new();
        if self.viewport.ready() {
            let size = self.viewport.natural;
            details.push_str(&format!(" · {} × {}", size.x, size.y));
        }
        details.push_str(&format!(" · {}", format_bytes(entry.size_bytes)));
        if self.images.len() > 1 {
            details.push_str(&format!(" · {} / {}", self.index + 1, self.images.len()));
        }
        h_flex()
            .absolute()
            .top_0()
            .left(px(24.))
            .right(px(76.))
            .h(px(72.))
            .items_center()
            .font_family(ui_sans())
            .text_size(px(12.))
            .child(
                chrome(cx)
                    .max_w_full()
                    .overflow_hidden()
                    .opacity(0.8)
                    .hover(|s| s.opacity(1.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(palette.text)
                            .child(entry.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(palette.muted)
                            .child(details),
                    ),
            )
    }

    fn hud(&self, palette: NachoPalette, cx: &mut Context<NachoApp>) -> Div {
        chrome(cx)
            .h(px(40.))
            .p(px(3.))
            .rounded(px(20.))
            .bg(palette.card.opacity(0.96))
            .border_1()
            .border_color(palette.floating_edge)
            .shadow_md()
            .child(self.button(Command::Out, palette, cx))
            .child(self.button(Command::Actual, palette, cx))
            .child(self.button(Command::In, palette, cx))
            .child(
                div()
                    .mx(px(4.))
                    .w(px(1.))
                    .h(px(16.))
                    .bg(palette.hairline_soft),
            )
            .child(self.button(Command::Fit, palette, cx))
    }

    fn button(
        &self,
        command: Command,
        palette: NachoPalette,
        cx: &mut Context<NachoApp>,
    ) -> AnyElement {
        let (icon, tip, target) = match command {
            Command::Close => ("x", "Close (Esc)", 36.),
            Command::Previous => ("chevron-left", "Previous (←)", 40.),
            Command::Next => ("chevron-right", "Next (→)", 40.),
            Command::Out => ("minus", "Zoom out (−)", 32.),
            Command::In => ("plus", "Zoom in (+)", 32.),
            Command::Actual => ("percent", "Actual size (1)", 32.),
            Command::Fit => ("maximize", "Fit (0)", 32.),
        };
        let view = &self.viewport;
        let enabled = match command {
            Command::Out => view.ready() && view.scale() > view.fit(),
            Command::In => view.ready() && view.scale() < MAX_SCALE,
            Command::Actual | Command::Fit => view.ready(),
            _ => true,
        };
        let mut button = chrome(cx)
            .id(tip)
            .size(px(target))
            .rounded(px(target / 2.))
            .justify_center()
            .text_color(palette.muted)
            .tooltip(move |window, cx| Tooltip::new(tip).build(window, cx));
        if matches!(command, Command::Actual) {
            let label = if view.ready() {
                format!("{}%", (view.scale() * 100.).round())
            } else {
                "—".to_owned()
            };
            button = button
                .w(px(60.))
                .font_family(ui_mono())
                .text_size(px(12.))
                .font_weight(FontWeight::MEDIUM)
                .child(label);
        } else {
            let size = if target == 40. { 18. } else { 16. };
            button = button.child(Icon::empty().path(resolve_icon_path(icon)).size(px(size)));
        }
        if !enabled {
            return button.opacity(0.35).into_any_element();
        }
        button
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .focus_visible(move |s| s.shadow(vec![palette.ring()]))
            .hover(move |s| s.bg(palette.hover).text_color(palette.text))
            .active(move |s| s.bg(palette.pressed))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.lightbox_command(command, cx);
            }))
            .into_any_element()
    }
}
