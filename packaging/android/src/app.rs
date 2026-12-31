mod app_update_plugin;
mod backend;
mod browser_auth;
mod controls;
mod downloads;
mod host;
pub(crate) mod ime;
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
use nacho_mobile_client::Credentials;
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

enum Launch {
    Unpaired(Pairing),
    Booting {
        setup: bool,
    },
    Ready(Session),
    Failed {
        error: String,
        retryable: bool,
        can_reset: bool,
    },
    Revoked,
}

struct Session {
    setup: Option<tokio::task::JoinHandle<()>>,
    view: Entity<NachoApp>,
    _signals: Task<()>,
    kernel: nacho_kernel::Kernel,
    origin: String,
}

struct Bootstrap {
    updates: updates::Updates,
    runtime: Arc<Runtime>,
    storage: Option<PathBuf>,
    launch: Launch,
    confirm_logout: bool,
    focus: FocusHandle,
    _insets: Task<()>,
    pairing_busy: Option<&'static str>,
    pairing_error: Option<String>,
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
            launch: Launch::Booting { setup: false },
            confirm_logout: false,
            focus: cx.focus_handle(),
            _insets: ime::observe(cx),
            pairing_busy: None,
            pairing_error: None,
        };
        app.focus.focus(window, cx);
        let back = cx.listener(Self::system_back);
        let keys = cx.intercept_keystrokes(back);
        cx.on_release(move |_, _| drop(keys)).detach();
        app.retry(window, cx);
        app
    }

    fn retry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.storage.as_deref().map(device::load) {
            Some(Ok(Some(credentials))) => self.mount(credentials, false, window, cx),
            Some(Ok(None)) => {
                self.launch = Launch::Unpaired(Pairing::Welcome);
                self.check_updates(cx);
            }
            Some(Err(_)) => self.fail("Could not read this device’s login.".into(), true),
            None => self.fail("Private storage unavailable. Restart Nacho.".into(), true),
        }
    }

    fn fail(&mut self, error: String, retryable: bool) {
        self.launch = Launch::Failed {
            error,
            retryable,
            can_reset: self.storage.is_some(),
        };
    }

    fn reset(&mut self, revoked: bool) {
        if self
            .storage
            .as_deref()
            .is_some_and(|root| device::forget(root).is_ok())
        {
            self.launch = if revoked {
                Launch::Revoked
            } else {
                Launch::Unpaired(Pairing::Welcome)
            };
        } else {
            self.fail("Could not clear private storage.".into(), false);
        }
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
        self.launch = Launch::Booting { setup: fresh };
        let job = self.runtime.spawn(host::start(
            root,
            credentials,
            fresh,
            self.updates.local.clone(),
            crate::platform::client_context(nacho_gpui::ui_viewport_for_window(window)),
        ));
        cx.spawn_in(window, async move |view, cx| {
            let result = job.await;
            let _ = view.update_in(cx, |this, window, cx| {
                match result {
                    Ok(Ok(mounted)) => this.show_session(mounted, window, cx),
                    Ok(Err(host::StartError::Revoked)) => this.reset(true),
                    Ok(Err(host::StartError::Retryable(error))) => this.fail(error, true),
                    Ok(Err(host::StartError::Fatal(error))) => this.fail(error, false),
                    Err(_) => this.fail("Startup interrupted.".into(), true),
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
            kernel,
            backend,
            signals,
            origin,
            notice,
            snapshot,
            setup,
        } = mounted;
        let sign_out = cx.listener(Self::request_logout);
        let view = cx.new(|cx| {
            NachoApp::with_backend_and_snapshot(
                self.runtime.clone(),
                Arc::new(backend),
                snapshot,
                window,
                cx,
            )
            .with_session_action("Sign out of Nacho…", "log-out", sign_out)
        });
        if let Some(notice) = notice {
            view.update(cx, |app, cx| app.push_toast(notice, true, cx));
        }
        self.launch = Launch::Ready(Session {
            setup,
            kernel,
            _signals: Self::observe_session(view.entity_id(), signals, window, cx),
            view,
            origin,
        });
    }

    fn observe_session(
        id: EntityId,
        mut signals: tokio::sync::mpsc::UnboundedReceiver<device::SessionSignal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |view, cx| {
            let Some(signal) = signals.recv().await else {
                return;
            };
            let _ = view.update_in(cx, |this, window, cx| {
                if matches!(&this.launch,Launch::Ready(s) if s.view.entity_id()==id) {
                    this.logout_local(Some(signal), window, cx);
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
        self.logout_local(None, window, cx);
    }

    fn logout_local(
        &mut self,
        signal: Option<device::SessionSignal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.launch, Launch::Ready(_)) {
            return;
        }
        let Launch::Ready(session) =
            std::mem::replace(&mut self.launch, Launch::Booting { setup: false })
        else {
            return;
        };
        self.confirm_logout = false;
        gpui_mobile::hide_keyboard();
        self.focus.focus(window, cx);
        let root = self.storage.clone();
        let failed = signal == Some(device::SessionSignal::SetupFailed);
        let revoked = signal == Some(device::SessionSignal::Unauthorized);
        let job = self.runtime.spawn(async move {
            if let Some(task) = session.setup {
                task.abort();
                let _ = task.await;
            }
            host::stop(session.kernel, signal.is_none()).await;
            !failed && root.is_some_and(|root| device::forget(&root).is_ok())
        });
        cx.spawn(async move |view, cx| {
            let erased = job.await.unwrap_or(false);
            let _ = view.update(cx, |this, cx| {
                if failed {
                    this.fail(
                        "Could not set up this phone. Check your connection and retry.".into(),
                        true,
                    );
                } else if !erased {
                    this.fail(
                        "Could not erase login. Clear storage in Android settings.".into(),
                        false,
                    );
                } else if revoked {
                    this.launch = Launch::Revoked;
                } else {
                    this.launch = Launch::Unpaired(Pairing::Welcome);
                    this.check_updates(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.launch, Launch::Unpaired(_)) {
            self.reset_pairing(window);
        }
        self.pairing_error = None;
        self.confirm_logout = false;
        self.focus.focus(window, cx);
        gpui_mobile::hide_keyboard();
    }
}
