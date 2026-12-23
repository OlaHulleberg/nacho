use super::*;

pub(super) const BG: u32 = 0x111419;
pub(super) const CARD: u32 = 0x1c2129;
pub(super) const ACCENT: u32 = 0xffbb63;
pub(super) const FG: u32 = 0xf6f7f9;
pub(super) const MUTED: u32 = 0xa7b0bf;

pub(super) fn col() -> Div {
    div().w_full().min_w_0().flex().flex_col().gap_3()
}

pub(super) fn row() -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .gap_2()
        .flex_shrink_0()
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
    cx: &mut Context<Shell>,
    action: impl Fn(&mut Shell, &mut Window, &mut Context<Shell>) + 'static,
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

impl Shell {
    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.page {
            Page::Welcome => self.welcome(cx).into_any_element(),
            Page::Threads => self.threads(cx).into_any_element(),
            Page::Chat => self.chat(cx).into_any_element(),
            Page::Create => self.new_thread(cx).into_any_element(),
            Page::Models => self.choose_model(cx).into_any_element(),
            Page::SignOut => self.sign_out(cx).into_any_element(),
            Page::Review => self.review(cx).into_any_element(),
        }
    }

    fn system_back(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let root = match self.page {
            Page::Welcome => self.pairing.is_none(),
            Page::Threads => !self.account.archived,
            _ => false,
        };
        if event.keystroke.key == "escape" && !root {
            window.prevent_default();
            cx.stop_propagation();
            if ime::height() > 0. {
                window.blur(cx);
                gpui_mobile::hide_keyboard();
            } else {
                self.back(window, cx);
            }
        }
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut root = col()
            .size_full()
            .overflow_hidden()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .text_size(px(16.))
            .on_key_down(cx.listener(Self::system_back));
        if let Some(win) = gpui_mobile::android::jni::platform().and_then(|p| p.primary_window()) {
            let safe = win.safe_area_insets_logical();
            root = root
                .pt(px(safe.top))
                .pb(px(safe.bottom.max(ime::height())))
                .pl(px(safe.left))
                .pr(px(safe.right));
        }
        root.child(
            col()
                .size_full()
                .p_3()
                .child(self.content(cx))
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
