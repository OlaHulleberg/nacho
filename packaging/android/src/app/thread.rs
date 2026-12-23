use super::{controls::*, *};
use gpui_component::input::Textarea;

impl Shell {
    pub(super) fn chat(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self
            .room
            .thread
            .as_ref()
            .map(|row| row.title.clone())
            .unwrap_or_default();
        let feed = &self.room.feed;
        let status = match feed.phase {
            Phase::Loading => "Loading history…",
            Phase::Ready => "Ready",
            Phase::Reconnecting => "Reconnecting…",
            Phase::Running => "Running",
            Phase::Offline => "Offline",
        };
        let mut history = pane("conversation").track_scroll(&self.room.scroll);
        if feed.history.is_empty() && feed.phase == Phase::Ready {
            history = history.child(note("Start the conversation below.").py_4());
        }
        history = history.child(crate::transcript::render(&feed.history, &feed.draft));
        if let Some(prompt) = &feed.outgoing
            && feed.draft.is_empty()
        {
            history = history.child(
                note(prompt.clone())
                    .px_3()
                    .py_2()
                    .bg(rgb(CARD))
                    .rounded_lg(),
            );
        }
        col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .child(
                row()
                    .child(button("Threads", false, cx, Self::back))
                    .child(heading(title).text_size(px(16.)))
                    .child(button("Refresh", false, cx, |this, _, cx| {
                        this.follow(None, cx)
                    })),
            )
            .child(history)
            .when(!feed.approvals.is_empty(), |view| {
                view.child(button("Review approval", true, cx, |this, _, _| {
                    this.page = Page::Review
                }))
            })
            .when(self.has_draft(), |view| {
                view.child(
                    row()
                        .child(button("Restore draft", false, cx, Self::recover).flex_1())
                        .child(button("Discard", false, cx, |this, _, _| {
                            this.clear_draft()
                        })),
                )
            })
            .child(self.composer(status, cx))
    }

    fn composer(&self, status: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self
            .room
            .selected
            .and_then(|i| self.room.models.get(i))
            .map(|m| format!("{}  /  {}", m.provider, m.model))
            .unwrap_or_else(|| "Select model".into());
        let running = self.room.feed.phase == Phase::Running;
        let can_send = running || self.room.feed.phase == Phase::Ready;
        let action = if running { "Steer" } else { "Send" };
        col()
            .gap_2()
            .flex_shrink_0()
            .child(
                row()
                    .child(
                        div()
                            .id("select")
                            .role(accesskit::Role::Button)
                            .aria_label("Choose model")
                            .flex_1()
                            .min_w_0()
                            .py_3()
                            .truncate()
                            .text_size(px(14.))
                            .text_color(rgb(ACCENT))
                            .child(selected)
                            .on_click(cx.listener(|this, _, window, cx| {
                                window.blur(cx);
                                this.page = Page::Models;
                                cx.notify();
                            })),
                    )
                    .child(note(status)),
            )
            .when_some(self.room.photo.as_ref(), |view, photo| {
                view.child(
                    row()
                        .child(note(photo.name.clone()).flex_1().truncate())
                        .child(button("Remove", false, cx, |this, _, _| {
                            this.room.photo = None
                        })),
                )
            })
            .child(Textarea::new(&self.editor).aria_label("Message"))
            .child(
                row()
                    .child(button("Image", false, cx, |this, _, cx| {
                        this.pick(false, cx)
                    }))
                    .when(running, |view| {
                        view.child(button("Stop", false, cx, |this, _, cx| this.stop(cx)))
                    })
                    .child(
                        button(action, true, cx, Self::submit)
                            .flex_1()
                            .when(!can_send || self.busy.is_some(), |view| view.opacity(0.5)),
                    ),
            )
    }
}
