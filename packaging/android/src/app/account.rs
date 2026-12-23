use super::*;
use crate::device;

impl Shell {
    pub(super) fn restore(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.storage.as_deref() else {
            self.error = Some("Private storage unavailable. Restart Nacho to pair.".into());
            return;
        };
        match device::load(root) {
            Ok(Some(credentials)) => self.connect(credentials, false, cx),
            Ok(None) => {}
            Err(_) => self.error = Some("Could not read this device’s login. Pair again.".into()),
        }
    }

    fn connect(&mut self, credentials: Credentials, save: bool, cx: &mut Context<Self>) {
        let client = match Client::new(credentials.clone()) {
            Ok(client) => client,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        if save
            && !self
                .storage
                .as_deref()
                .is_some_and(|root| device::save(root, &credentials).is_ok())
        {
            self.error =
                Some("Could not save login. Revoke this device on desktop and pair again.".into());
            return;
        }
        self.account.client = Some(client);
        self.account.origin = credentials.origin;
        self.library(cx);
    }

    pub(super) fn preview(&mut self, code: String) {
        self.error = None;
        match Client::pairing_origin(code.trim()) {
            Ok(origin) => self.pairing = Some((origin, code)),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub(super) fn pair(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() || self.storage.is_none() {
            return;
        }
        let Some((_, code)) = self.pairing.take() else {
            return;
        };
        self.request(
            "Connecting…",
            async move { Client::pair(code.trim()).await },
            |this, credentials, cx| this.connect(credentials, true, cx),
            cx,
        );
    }

    pub(super) fn logout(&mut self, cx: &mut Context<Self>) {
        if let Some(root) = &self.storage
            && device::forget(root).is_err()
        {
            self.error = Some("Could not erase login. Clear storage in Android settings.".into());
            return;
        }
        self.reset();
        self.account = Directory::default();
        self.page = Page::Welcome;
        cx.notify();
    }

    pub(super) fn library(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.account.client.clone() else {
            return;
        };
        self.reset();
        self.page = Page::Threads;
        self.request(
            "Syncing threads…",
            async move { client.threads().await },
            |this, threads, _| {
                this.account.threads = threads;
            },
            cx,
        );
    }

    pub(super) fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.account.client.clone() else {
            return;
        };
        let title = self.editor.read(cx).value().trim().to_owned();
        if title.is_empty() {
            self.error = Some("Give this thread a title.".into());
            return;
        }
        window.blur(cx);
        (self.editor, self._typing) = Self::input(window, cx);
        self.request(
            "Creating…",
            async move {
                let id = client.create(&title).await?;
                Ok(Thread {
                    id,
                    title,
                    archived: false,
                    running: false,
                    model: None,
                })
            },
            |this, thread, cx| {
                this.account.archived = false;
                this.account.threads.insert(0, thread.clone());
                this.enter(thread, cx);
            },
            cx,
        );
    }

    pub(super) fn archive(&mut self, thread: Thread, cx: &mut Context<Self>) {
        let Some(client) = self.account.client.clone() else {
            return;
        };
        self.request(
            "Updating…",
            async move {
                client.archive(&thread.id, !thread.archived).await?;
                Ok(thread)
            },
            |this, thread, _| {
                if let Some(row) = this
                    .account
                    .threads
                    .iter_mut()
                    .find(|row| row.id == thread.id)
                {
                    row.archived = !thread.archived;
                }
            },
            cx,
        );
    }

    pub(super) fn models(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.account.client.clone() else {
            return;
        };
        self.request(
            "Loading models…",
            async move { client.models().await },
            |this, models, _| {
                let room = &mut this.room;
                room.selected = match room.selected.and_then(|i| room.models.get(i)) {
                    Some(old) => models.iter().position(|m| {
                        m.model == old.model
                            && m.provider == old.provider
                            && m.account_id == old.account_id
                            && m.base_url == old.base_url
                    }),
                    None => room
                        .thread
                        .as_ref()
                        .and_then(|thread| thread.model_index(&models)),
                };
                room.models = models;
            },
            cx,
        );
    }
}
