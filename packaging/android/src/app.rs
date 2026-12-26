mod backend;
mod controls;
mod ime;
mod installer;
mod pairing;
mod scanner;
mod updates;
use pairing::Pairing;

use crate::device;
use backend::DeviceBackend;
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
    _revocation: Task<()>,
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
        save: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        let (revocation, rejected) = device::Revocation::channel();
        let backend = Arc::new(DeviceBackend {
            client: client.clone(),
            revocation,
        });
        let sign_out = cx.listener(Self::request_logout);
        let check = cx.listener(|this, _: &ClickEvent, _, cx| this.check_updates(true, cx));
        let label = self.updates.label();
        let view = cx.new(|cx| {
            NachoApp::with_backend(self.runtime.clone(), backend, window, cx)
                .with_session_action(label, "refresh-cw", check)
                .with_session_action("Sign out of Nacho…", "log-out", sign_out)
        });
        self.session = Some(Session {
            client,
            worker: None,
            check: None,
            _revocation: Self::observe_revocation(view.entity_id(), rejected, window, cx),
            view,
            origin: credentials.origin,
        });
        if save {
            self.check_worker(false, cx);
        }
    }

    fn observe_revocation(
        id: EntityId,
        rejected: tokio::sync::oneshot::Receiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn_in(window, async move |view, cx| {
            if rejected.await.is_err() {
                return;
            }
            let _ = view.update_in(cx, |this, window, cx| {
                if this
                    .session
                    .as_ref()
                    .is_some_and(|s| s.view.entity_id() == id)
                {
                    this.logout(window, cx);
                    this.error.get_or_insert_with(|| {
                        "Device access expired or revoked. Pair this phone again.".into()
                    });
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
        self.session = None;
        self.confirm_logout = false;
        self.error = None;
        gpui_mobile::hide_keyboard();
        if let Some(root) = &self.storage
            && device::forget(root).is_err()
        {
            self.error = Some("Could not erase login. Clear storage in Android settings.".into());
        }
        self.focus.focus(window, cx);
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_pairing(window);
        self.error = None;
        self.confirm_logout = false;
        self.focus.focus(window, cx);
        gpui_mobile::hide_keyboard();
    }
}
