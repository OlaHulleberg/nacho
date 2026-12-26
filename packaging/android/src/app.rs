mod backend;
mod controls;
mod host;
mod ime;
mod installer;
mod pairing;
mod scanner;
mod updates;
use pairing::Pairing;

use crate::device;
use backend::HostBackend;
use gpui::{prelude::*, *};
use gpui_component::{Root, Theme, ThemeMode};
use nacho_gpui::NachoApp;
use nacho_mobile_client::{Client, Credentials};
use std::{path::PathBuf, sync::Arc};
use tokio::runtime::Runtime;

pub fn open(cx: &mut App, storage: Option<PathBuf>) {
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        log::error!("Could not start networking");
        return;
    };
    gpui_component::init(cx);
    Theme::change(ThemeMode::Dark, None, cx);
    let opening = cx.open_window(WindowOptions::default(), move |window, cx| {
        let view = cx.new(|cx| Bootstrap::new(runtime, storage, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |_| {
        if opening.await.is_err() {
            log::error!("Could not open the Android window");
        }
    })
    .detach();
    cx.activate(true);
}

struct Session {
    client: Client,
    worker: Option<String>,
    check: Option<Task<()>>,
    view: Entity<NachoApp>,
    _signals: Task<()>,
    kernel: nacho_kernel::Kernel,
    origin: String,
}

struct Bootstrap {
    updates: updates::Updates,
    runtime: Arc<Runtime>,
    storage: Option<PathBuf>,
    pairing: Pairing,
    session: Option<Session>,
    confirm_logout: bool,
    focus: FocusHandle,
    _insets: Task<()>,
    busy: Option<&'static str>,
    error: Option<String>,
}

impl Bootstrap {
    fn new(
        runtime: Runtime,
        storage: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut app = Self {
            runtime: Arc::new(runtime),
            updates: updates::Updates::new(cx),
            storage,
            pairing: Pairing::Welcome,
            session: None,
            confirm_logout: false,
            focus: cx.focus_handle(),
            _insets: ime::observe(cx),
            busy: None,
            error: None,
        };
        app.focus.focus(window, cx);
        let back = cx.listener(Self::system_back);
        let keys = cx.intercept_keystrokes(back);
        cx.on_release(move |_, _| drop(keys)).detach();
        match app.storage.as_deref().map(device::load) {
            Some(Ok(Some(credentials))) => app.mount(credentials, false, window, cx),
            Some(Ok(None)) => {}
            Some(Err(_)) => {
                app.error = Some("Could not read this device’s login. Pair again.".into())
            }
            None => app.error = Some("Private storage unavailable. Restart Nacho to pair.".into()),
        }
        app.check_updates(false, cx);
        app
    }

    fn mount(
        &mut self,
        credentials: Credentials,
        fresh: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.storage.clone() else {
            return;
        };
        self.busy = Some("Opening Nacho…");
        let job = self.runtime.spawn(host::start(root, credentials, fresh));
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(Ok(mounted)) => this.show_session(mounted, window, cx),
                    Ok(Err(error)) => this.error = Some(error),
                    Err(_) => this.error = Some("Startup interrupted. Restart Nacho.".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn show_session(
        &mut self,
        mounted: host::Mounted,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host::Mounted {
            client,
            kernel,
            backend,
            signals,
            origin,
            notice,
        } = mounted;
        let sign_out = cx.listener(Self::request_logout);
        let check = cx.listener(|this, _: &ClickEvent, _, cx| this.check_updates(true, cx));
        let label = self.updates.label();
        let view = cx.new(|cx| {
            NachoApp::with_backend(self.runtime.clone(), Arc::new(backend), window, cx)
                .with_session_action(label, "refresh-cw", check)
                .with_session_action("Sign out of Nacho…", "log-out", sign_out)
        });
        if let Some(notice) = notice {
            view.update(cx, |app, cx| app.push_toast(notice, true, cx));
        }
        self.session = Some(Session {
            kernel,
            client,
            worker: None,
            check: None,
            _signals: Self::observe_session(view.entity_id(), signals, window, cx),
            view,
            origin,
        });
        self.check_worker(false, cx);
    }

    fn observe_session(
        id: EntityId,
        signals: tokio::sync::oneshot::Receiver<device::SessionSignal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |view, cx| {
            let Ok(signal) = signals.await else {
                return;
            };
            let _ = view.update_in(cx, |this, window, cx| {
                if this
                    .session
                    .as_ref()
                    .is_some_and(|s| s.view.entity_id() == id)
                {
                    let revoked = signal == device::SessionSignal::Unauthorized;
                    let message = revoked
                        .then_some("Device access expired or revoked. Pair this phone again.");
                    this.logout_local(revoked, message, window, cx);
                    cx.notify();
                }
            });
        })
    }

    fn request_logout(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.confirm_logout = true;
        self.focus.focus(window, cx);
        gpui_mobile::hide_keyboard();
        cx.notify();
    }

    fn logout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.logout_local(true, None, window, cx);
    }

    fn logout_local(
        &mut self,
        sign_out: bool,
        message: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session.take() else {
            return;
        };
        self.confirm_logout = false;
        self.error = message.map(str::to_owned);
        self.pairing = Pairing::Welcome;
        self.busy = Some("Signing out…");
        gpui_mobile::hide_keyboard();
        self.focus.focus(window, cx);
        let root = self.storage.clone();
        let kernel = session.kernel;
        let job = self.runtime.spawn(async move {
            host::stop(kernel, sign_out).await;
            root.is_some_and(|root| device::forget(&root).is_ok())
        });
        cx.spawn(async move |view, cx| {
            let erased = job.await.unwrap_or(false);
            let _ = view.update(cx, |this, cx| {
                this.busy = None;
                if !erased {
                    this.error =
                        Some("Could not erase login. Clear storage in Android settings.".into());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_pairing(window);
        self.error = None;
        self.confirm_logout = false;
        self.focus.focus(window, cx);
        gpui_mobile::hide_keyboard();
    }
}
