use super::{controls::*, *};
use crate::updater::{self, Installed, Latest};
use std::time::{Duration, Instant};

#[derive(Default)]
enum Status {
    #[default]
    Idle,
    Checking,
    Notice(String),
    Ready(Latest),
    Permission(Latest),
    Installing(String),
}

pub(super) struct Updates {
    local: Option<Arc<Installed>>,
    last: Option<Instant>,
    dismissed: Option<u64>,
    status: Status,
    check: Option<Task<()>>,
    _resume: Task<()>,
}

impl Updates {
    pub(super) fn new(cx: &mut Context<Bootstrap>) -> Self {
        let mut active = backend::ACTIVE.subscribe();
        let resume = cx.spawn(async move |view, cx| {
            while active.changed().await.is_ok() {
                if *active.borrow_and_update()
                    && view
                        .update(cx, |this, cx| this.check_updates(false, cx))
                        .is_err()
                {
                    break;
                }
            }
        });
        let local = installer::installed().map(Arc::new);
        let dismissed = local.as_ref().and_then(|app| {
            std::fs::read_to_string(app.cache.join("dismissed-version"))
                .ok()?
                .parse()
                .ok()
        });
        Self {
            local,
            last: None,
            dismissed,
            status: Status::Idle,
            check: None,
            _resume: resume,
        }
    }

    pub(super) fn label(&self) -> String {
        self.local.as_ref().map_or_else(
            || "Check for updates".into(),
            |local| format!("Check for updates (v{})", local.version_name),
        )
    }

    fn dismiss(&mut self) {
        if let Status::Ready(release) | Status::Permission(release) = &self.status {
            self.dismissed = Some(release.version_code);
            if let Some(local) = &self.local {
                let _ = std::fs::write(
                    local.cache.join("dismissed-version"),
                    release.version_code.to_string(),
                );
            }
        }
        self.status = Status::Idle;
    }
}

impl Bootstrap {
    pub(super) fn check_worker(&mut self, manual: bool, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        let task = self.runtime.spawn(updater::worker(session.client.clone()));
        session.check = Some(cx.spawn(async move |view, cx| {
            let result = task.await.ok().flatten();
            let _ = view.update(cx, |this, cx| {
                if let Some(session) = &mut this.session {
                    session.worker = match result {
                        Some(status) if status.newer || manual => Some(status.message),
                        None if manual => Some("Cloud Worker status unavailable.".into()),
                        _ => None,
                    };
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn check_updates(&mut self, manual: bool, cx: &mut Context<Self>) {
        if !manual
            && self
                .updates
                .last
                .is_some_and(|t| t.elapsed() < Duration::from_secs(900))
        {
            return;
        }
        if matches!(self.updates.status, Status::Installing(_)) {
            return;
        }
        self.updates.last = Some(Instant::now());
        self.check_worker(manual, cx);
        let Some(local) = self.updates.local.clone() else {
            return;
        };
        if !manual && !local.automatic() {
            return;
        }
        if manual {
            self.updates.dismissed = None;
            self.updates.status = Status::Checking;
            cx.notify();
        }
        let task = self
            .runtime
            .spawn(async move { updater::check(&local).await });
        self.updates.check = Some(cx.spawn(async move |view, cx| {
            let result = task.await.unwrap_or(Err("Android update check failed."));
            let _ = view.update(cx, |this, cx| {
                let updates = &mut this.updates;
                if matches!(updates.status, Status::Installing(_)) {
                    return;
                }
                updates.status = match result {
                    Ok(Some(release)) if updates.dismissed != Some(release.version_code) => {
                        Status::Ready(release)
                    }
                    Ok(None) if manual => Status::Notice("Android app up to date.".into()),
                    Err(error) if manual => Status::Notice(error.into()),
                    Err(_) => return,
                    _ => Status::Idle,
                };
                cx.notify();
            });
        }));
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(local) = self.updates.local.clone() else {
            return;
        };
        let (Status::Ready(release) | Status::Permission(release)) = &self.updates.status else {
            return;
        };
        let release = release.clone();
        self.updates.check = None;
        self.updates.status = match installer::allowed() {
            Ok(false) => Status::Permission(release),
            Err(_) => Status::Notice("Could not open install settings.".into()),
            Ok(true) => {
                self.download(local, release, cx);
                Status::Installing("Downloading 0%".into())
            }
        };
        cx.notify();
    }

    fn download(&self, local: Arc<Installed>, release: Latest, cx: &mut Context<Self>) {
        let (send, mut progress) = tokio::sync::watch::channel(0);
        let task = self.runtime.spawn(async move {
            updater::download(&local, release, |percent| {
                send.send_replace(percent);
            })
            .await?;
            drop(send);
            installer::commit(&local).await
        });
        cx.spawn(async move |view, cx| {
            while progress.changed().await.is_ok() {
                let percent = *progress.borrow_and_update();
                let _ = view.update(cx, |this, cx| {
                    this.updates.status = Status::Installing(if percent == 100 {
                        "Waiting for Android installer…".into()
                    } else {
                        format!("Downloading {percent}%")
                    });
                    cx.notify();
                });
            }
            let result = task.await.unwrap_or_else(|_| Err("Update failed.".into()));
            let _ = view.update(cx, |this, cx| {
                this.updates.status =
                    Status::Notice(result.err().unwrap_or_else(|| "Update installed.".into()));
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn update_bar(&self, cx: &mut Context<Self>) -> Option<(Div, f32)> {
        let worker = self.session.as_ref().and_then(|s| s.worker.clone());
        let status = &self.updates.status;
        let mut content = col().flex_1().gap_0();
        if worker.is_none() && matches!(status, Status::Idle) {
            return None;
        }
        let mut height = 8.;
        if let Some(message) = worker {
            let lines = if message.len() > 60 { 3 } else { 2 };
            height += 20. * lines as f32;
            content = content.child(note(message).line_clamp(lines));
        }
        if !matches!(status, Status::Idle) {
            height += 44.;
            content = content.child(self.app_status(cx));
        }
        let bar = div()
            .flex()
            .items_center()
            .w_full()
            .flex_none()
            .bg(rgb(CARD))
            .px_2()
            .h(px(height))
            .child(content)
            .when(
                !matches!(status, Status::Installing(_) | Status::Checking),
                |bar| {
                    bar.child(button("×", false, cx, |this, _, _| {
                        this.updates.dismiss();
                        if let Some(session) = &mut this.session {
                            session.worker = None;
                        }
                    }))
                },
            );
        Some((bar, height))
    }

    fn app_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let label = match &self.updates.status {
            Status::Ready(release) => format!("Update to {}", release.version_name),
            Status::Permission(_) => {
                return div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(note("Allow this source, then tap Install again.").flex_1())
                    .child(button("Install", true, cx, |this, _, cx| this.install(cx)))
                    .into_any_element();
            }
            Status::Installing(text) | Status::Notice(text) => {
                return note(text.clone()).line_clamp(2).into_any_element();
            }
            Status::Checking => return note("Checking for updates…").into_any_element(),
            Status::Idle => return div().into_any_element(),
        };
        div()
            .id("install-update")
            .role(accesskit::Role::Button)
            .aria_label(label.clone())
            .flex()
            .items_center()
            .h(px(44.))
            .text_sm()
            .text_color(rgb(ACCENT))
            .child(label)
            .on_click(cx.listener(|this, _, _, cx| this.install(cx)))
            .into_any_element()
    }
}
