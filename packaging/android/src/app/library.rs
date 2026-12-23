use super::{controls::*, *};
use gpui_component::input::Textarea;

impl Shell {
    pub(super) fn threads(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let archive = self.account.archived;
        let title = if archive { "Archive" } else { "Threads" };
        let toggle = if archive { "Threads" } else { "Archive" };
        let mut list = pane("library").gap_2();
        let mut count = 0;
        for (i, thread) in self.account.threads.iter().enumerate() {
            if thread.archived == archive {
                count += 1;
                list = list.child(self.entry(i, thread, cx));
            }
        }
        if count == 0 && self.busy.is_none() {
            list = list.child(
                note(if archive {
                    "No archived threads."
                } else {
                    "No Cloud threads. Create your first thread below."
                })
                .py_5(),
            );
        }
        col()
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .child(heading(title))
                    .child(button(toggle, false, cx, |this, _, _| {
                        this.account.archived = !this.account.archived
                    }))
                    .child(button("Refresh", false, cx, |this, _, cx| this.library(cx))),
            )
            .child(note(self.account.origin.clone()).truncate())
            .child(list)
            .child(
                row()
                    .child(button("Sign out", false, cx, |this, _, _| {
                        this.page = Page::SignOut
                    }))
                    .child(
                        button("+ New thread", true, cx, |this, window, cx| {
                            if this.busy.is_none() {
                                this.page = Page::Create;
                                this.editor.update(cx, |input, cx| input.focus(window, cx));
                            }
                        })
                        .flex_1(),
                    ),
            )
    }

    fn entry(&self, index: usize, thread: &Thread, cx: &mut Context<Self>) -> impl IntoElement {
        let open = thread.clone();
        let update = thread.clone();
        let label = if thread.archived {
            "Restore"
        } else {
            "Archive"
        };
        let title = if thread.title.trim().is_empty() {
            thread.id.clone()
        } else {
            thread.title.clone()
        };
        row()
            .id(("row", index))
            .rounded_lg()
            .bg(rgb(CARD))
            .p_2()
            .child(
                col()
                    .id("open")
                    .role(accesskit::Role::Button)
                    .aria_label(title.clone())
                    .gap_1()
                    .px_2()
                    .py_2()
                    .flex_1()
                    .min_h(px(52.))
                    .justify_center()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .when(thread.running, |view| {
                        view.child(note("Running").text_color(rgb(ACCENT)))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.enter(open.clone(), cx))),
            )
            .when(!thread.running, |view| {
                view.child(
                    button(label, false, cx, move |this, _, cx| {
                        this.archive(update.clone(), cx)
                    })
                    .bg(rgb(BG))
                    .text_color(rgb(MUTED)),
                )
            })
    }

    pub(super) fn new_thread(&self, cx: &mut Context<Self>) -> impl IntoElement {
        pane("new")
            .child(heading("New thread").flex_none())
            .child(note("Thread title"))
            .child(Textarea::new(&self.editor).aria_label("Thread title"))
            .child(button("Create thread", true, cx, Self::create))
            .child(button("Cancel", false, cx, Self::back))
    }

    pub(super) fn choose_model(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = pane("models");
        if self.room.models.is_empty() && self.busy.is_none() {
            list = list.child(note(
                "No models found. Configure a provider or harness on desktop, sync, then refresh.",
            ));
        }
        for (i, model) in self.room.models.iter().enumerate() {
            let color = if self.room.selected == Some(i) {
                ACCENT
            } else {
                FG
            };
            let account = model
                .account_id
                .as_deref()
                .map(|id| format!(" · {id}"))
                .unwrap_or_default();
            list = list.child(
                col()
                    .id(("model", i))
                    .role(accesskit::Role::Button)
                    .aria_label(model.model.clone())
                    .gap_1()
                    .p_3()
                    .rounded_lg()
                    .bg(rgb(CARD))
                    .flex_shrink_0()
                    .child(note(format!("{}{account}", model.provider)))
                    .child(div().text_color(rgb(color)).child(model.model.clone()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.room.selected = Some(i);
                        this.page = Page::Chat;
                        cx.notify();
                    })),
            );
        }
        col()
            .flex_1()
            .min_h_0()
            .child(
                row()
                    .child(button("Back", false, cx, Self::back))
                    .child(heading("Models"))
                    .child(button("Refresh", false, cx, |this, _, cx| this.models(cx))),
            )
            .child(note("Cloud providers and remote harnesses"))
            .child(list)
    }
}
