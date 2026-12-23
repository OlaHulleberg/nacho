use super::*;
use crate::feed::{self, Message, Update};

impl Shell {
    pub(super) fn enter(&mut self, thread: Thread, cx: &mut Context<Self>) {
        self.reset();
        self.page = Page::Chat;
        self.room.thread = Some(thread);
        self.follow(None, cx);
        self.models(cx);
    }

    fn channel(&self) -> Option<(Client, String)> {
        Some((
            self.account.client.clone()?,
            self.room.thread.as_ref()?.id.clone(),
        ))
    }

    pub(super) fn follow(&mut self, message: Option<Message>, cx: &mut Context<Self>) {
        let Some((client, id)) = self.channel() else {
            return;
        };
        if let Some(reader) = self.room.reader.take() {
            reader.abort();
        }
        self.error = None;
        let epoch = self.epoch;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let cursor = self.room.feed.cursor();
        self.room.sending = message.is_some();
        self.room.feed.phase = if message.is_some() {
            Phase::Running
        } else {
            Phase::Loading
        };
        let job = self
            .runtime
            .spawn(feed::follow(client, id, cursor, message, tx))
            .abort_handle();
        self.room.reader = Some(job.clone());
        self.jobs.retain(|job| !job.is_finished());
        self.jobs.push(job.clone());
        cx.spawn(async move |view, cx| {
            while let Some(update) = rx.recv().await {
                let result = view.update(cx, |this, cx| {
                    if this.epoch != epoch
                        || this.room.reader.as_ref().map(AbortHandle::id) != Some(job.id())
                    {
                        return false;
                    }
                    this.apply(update);
                    cx.notify();
                    true
                });
                if !matches!(result, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn apply(&mut self, update: Update) {
        if self.room.sending {
            if matches!(update, Update::Finished(None)) {
                self.clear_draft();
            }
            if matches!(update, Update::Finished(_) | Update::Offline(_)) {
                self.room.sending = false;
            }
        }
        let scroll = &self.room.scroll;
        let pinned = scroll.max_offset().y + scroll.offset().y < px(56.);
        if let Some(error) = self.room.feed.apply(update) {
            self.error = Some(error);
        }
        if pinned {
            scroll.scroll_to_bottom();
        }
    }

    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((client, id)) = self.channel() else {
            return;
        };
        let text = self.editor.read(cx).value().trim().to_owned();
        if self.busy.is_some() || (text.is_empty() && self.room.photo.is_none()) {
            return;
        }
        if self.has_draft() {
            self.error =
                Some("Restore or discard the last draft before sending another message.".into());
            return;
        }
        match self.room.feed.phase {
            Phase::Ready => {
                let Some(model) = self
                    .room
                    .selected
                    .and_then(|i| self.room.models.get(i))
                    .cloned()
                else {
                    self.page = Page::Models;
                    if self.room.models.is_empty() {
                        self.models(cx);
                    }
                    return;
                };
                let photos: Vec<_> = self.room.photo.take().into_iter().collect();
                self.remember(&text, &photos);
                self.room.feed.outgoing = Some(text.clone());
                self.follow(
                    Some(Message {
                        text,
                        model,
                        photos,
                    }),
                    cx,
                );
            }
            Phase::Running => {
                let photos: Vec<_> = self.room.photo.take().into_iter().collect();
                self.remember(&text, &photos);
                self.room.sending = false;
                self.request(
                    "Steering…",
                    async move { client.steer_with_images(&id, &text, photos).await },
                    |this, _, _| this.clear_draft(),
                    cx,
                );
            }
            _ => return,
        }
        self.editor
            .update(cx, |input, cx| input.set_value("", window, cx));
        window.blur(cx);
        gpui_mobile::hide_keyboard();
        self.room.scroll.scroll_to_bottom();
    }

    fn remember(&mut self, text: &str, photos: &[ImageAttachment]) {
        if let Some(thread) = &self.room.thread {
            self.account.recover.insert(
                thread.id.clone(),
                Draft {
                    text: text.into(),
                    photo: photos.first().cloned(),
                },
            );
        }
    }

    pub(super) fn has_draft(&self) -> bool {
        !self.room.sending
            && self.busy.is_none()
            && self
                .room
                .thread
                .as_ref()
                .is_some_and(|thread| self.account.recover.contains_key(&thread.id))
    }

    pub(super) fn clear_draft(&mut self) {
        if let Some(thread) = &self.room.thread {
            self.account.recover.remove(&thread.id);
        }
    }

    pub(super) fn recover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editor.read(cx).value().is_empty() || self.room.photo.is_some() {
            self.error = Some("Clear your current message before restoring this draft.".into());
            return;
        }
        let Some(thread) = &self.room.thread else {
            return;
        };
        let Some(draft) = self.account.recover.remove(&thread.id) else {
            return;
        };
        self.room.photo = draft.photo;
        self.editor
            .update(cx, |input, cx| input.set_value(draft.text, window, cx));
        self.error = Some(
            "Check the thread before resending. The previous request may have succeeded.".into(),
        );
    }

    pub(super) fn stop(&mut self, cx: &mut Context<Self>) {
        let Some((client, id)) = self.channel() else {
            return;
        };
        self.request(
            "Stopping…",
            async move { client.stop(&id).await },
            |this, _, cx| this.follow(None, cx),
            cx,
        );
    }

    pub(super) fn resolve(&mut self, request: String, action: String, cx: &mut Context<Self>) {
        let Some((client, id)) = self.channel() else {
            return;
        };
        self.request(
            "Submitting decision…",
            async move {
                client.resolve_approval(&id, &request, &action).await?;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                Ok(())
            },
            |this, _, cx| {
                this.room.feed.approvals.clear();
                this.page = Page::Chat;
                this.follow(None, cx);
            },
            cx,
        );
    }
}
