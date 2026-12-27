use super::*;

pub(super) const BG: u32 = 0x111419;
pub(super) const CARD: u32 = 0x1c2129;
pub(super) const ACCENT: u32 = 0xffbb63;
pub(super) const FG: u32 = 0xf6f7f9;
pub(super) const MUTED: u32 = 0xa7b0bf;

pub(super) fn col() -> Div {
    div().w_full().min_w_0().flex().flex_col().gap_3()
}

pub(super) fn note(text: impl Into<SharedString>) -> Div {
    div()
        .text_color(rgb(MUTED))
        .text_size(px(14.))
        .line_height(px(20.))
        .child(text.into())
}

pub(super) fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .font_weight(FontWeight::BOLD)
        .text_size(px(21.))
        .child(text.into())
}

pub(super) fn pane(id: &'static str) -> Stateful<Div> {
    col().id(id).flex_1().min_h_0().overflow_y_scroll()
}

pub(super) fn button(
    label: &'static str,
    primary: bool,
    cx: &mut Context<Bootstrap>,
    action: impl Fn(&mut Bootstrap, &mut Window, &mut Context<Bootstrap>) + 'static,
) -> Stateful<Div> {
    div()
        .id(label)
        .role(accesskit::Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_center()
        .h(px(48.))
        .px_3()
        .flex_shrink_0()
        .text_size(px(15.))
        .font_weight(FontWeight::SEMIBOLD)
        .rounded_lg()
        .bg(rgb(if primary { ACCENT } else { CARD }))
        .text_color(rgb(if primary { BG } else { FG }))
        .active(|style| style.opacity(0.7))
        .child(label)
        .on_click(cx.listener(move |this, _, window, cx| {
            action(this, window, cx);
            cx.notify();
        }))
}

impl Bootstrap {
    pub(super) fn system_back(
        &mut self,
        event: &KeystrokeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.key != "escape"
            || window.default_prevented()
            || !self.focus.is_rendered(window)
            || (matches!(self.pairing, Pairing::Welcome) && self.session.is_none())
        {
            return;
        }
        if let Some(session) = &self.session
            && !self.confirm_logout
        {
            session.view.update(cx, |view, cx| {
                view.handle_system_back(ime::height() > 0., window, cx);
            });
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        self.back(window, cx);
        cx.notify();
    }
}

impl Render for Bootstrap {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = col()
            .size_full()
            .overflow_hidden()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .text_size(px(16.))
            .track_focus(&self.focus);
        let insets = ime::insets();
        root = root
            .pt(insets.top)
            .pb(insets.bottom)
            .pl(insets.left)
            .pr(insets.right);
        if let Some(bar) = self.update_bar(cx) {
            root = root.gap_0().child(bar);
        }
        let content = match &self.session {
            Some(session) if self.confirm_logout => {
                self.sign_out(&session.origin, cx).into_any_element()
            }
            Some(session) => {
                session.view.update(cx, |view, cx| {
                    view.set_viewport_insets(insets, cx);
                    view.set_system_gesture_insets(ime::system_gesture_insets(), cx);
                });
                return root.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(session.view.clone()),
                );
            }
            None => self.welcome(window, cx).into_any_element(),
        };
        root.child(
            col()
                .flex_1()
                .min_h_0()
                .p_3()
                .child(content)
                .when_some(self.busy, |view, busy| {
                    view.child(note(busy).flex_shrink_0())
                })
                .when_some(self.error.clone(), |view, error| {
                    view.child(
                        note(error)
                            .text_color(rgb(0xffab9f))
                            .id("dismiss")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.error = None;
                                cx.notify();
                            })),
                    )
                }),
        )
    }
}
