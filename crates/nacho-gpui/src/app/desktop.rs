use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, AppContext as _, Context, Entity, FontWeight, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, img, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{Sizable as _, Size, h_flex, v_flex};
use nacho_host_local::client::{WatchEvent, WatchOptions};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::client::{DEFAULT_LOCAL_RPC_URL, EndpointKind, NachoClient};
use crate::render_controls::connection_button;
use crate::theme::NachoPalette;
use crate::transport::{LaunchMode, UiTransport, boot_in_process};

use super::sync::{fetch_initial_snapshot_with_backoff, run_on_tokio};
use super::{ConnectionStatus, NachoApp, RefreshSignal, Session};
use crate::backend::UiClient;

pub(super) struct Desktop {
    mode: LaunchMode,
    pub(super) transport: Option<Arc<UiTransport>>,
    fallback_endpoint_input: Option<Entity<InputState>>,
    ws_target_tx: Option<watch::Sender<EndpointKind>>,
}

impl Desktop {
    pub(super) fn new(mode: LaunchMode) -> Self {
        Self {
            mode,
            transport: None,
            fallback_endpoint_input: None,
            ws_target_tx: None,
        }
    }

    pub(super) fn render_startup(
        &self,
        app: &NachoApp,
        window: &mut Window,
        cx: &mut Context<NachoApp>,
    ) -> AnyElement {
        match &self.mode {
            LaunchMode::Remote(endpoint) => {
                render_fallback_connect(self, app, endpoint, window, cx).into_any_element()
            }
            LaunchMode::InProcess { .. } => {
                super::render_startup(app, app.palette, window, cx).into_any_element()
            }
        }
    }
}

impl NachoApp {
    pub(crate) fn new(
        runtime: Arc<tokio::runtime::Runtime>,
        mode: LaunchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut app = Self::mount(
            runtime,
            Session::Desktop(Desktop::new(mode.clone())),
            window,
            cx,
        );
        match mode {
            LaunchMode::InProcess { db_path, safe_mode } => {
                app.start_in_process_boot(db_path, safe_mode, cx);
            }
            LaunchMode::Remote(endpoint) => {
                app.setup_remote(endpoint, window, cx);
                app.refresh_snapshot(cx);
            }
        }
        app
    }

    pub(crate) fn transport(&self) -> Option<Arc<UiTransport>> {
        match &self.session {
            Session::Desktop(desktop) => desktop.transport.clone(),
            Session::Injected(_) => None,
        }
    }

    pub(super) fn retry_boot(&mut self, cx: &mut Context<Self>) {
        if let Session::Desktop(desktop) = &self.session
            && let LaunchMode::InProcess { db_path, safe_mode } = &desktop.mode
        {
            self.start_in_process_boot(db_path.clone(), *safe_mode, cx);
        }
    }

    fn setup_remote(
        &mut self,
        endpoint: EndpointKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Session::Desktop(desktop) = &mut self.session else {
            return;
        };
        let initial_url = endpoint.display_url().to_owned();
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder(DEFAULT_LOCAL_RPC_URL);
            state.set_value(initial_url, window, cx);
            state
        });
        cx.subscribe_in(&input, window, NachoApp::on_fallback_enter)
            .detach();
        let client = Arc::new(NachoClient::for_remote(&endpoint));
        let transport = Arc::new(UiTransport::Remote {
            client: Arc::clone(&client),
            endpoint: endpoint.clone(),
        });
        let (ws_target_tx, ws_target_rx) = watch::channel(endpoint.clone());
        self.runtime.spawn(run_ws_listener(
            client,
            ws_target_rx,
            self.refresh.notify_tx.clone(),
        ));
        desktop.transport = Some(transport);
        desktop.fallback_endpoint_input = Some(input);
        desktop.ws_target_tx = Some(ws_target_tx);
    }

    fn start_in_process_boot(
        &mut self,
        db_path: Option<PathBuf>,
        safe_mode: bool,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let notify_tx = self.refresh.notify_tx.clone();
        let viewport = self.refresh.viewport.subscribe();
        self.connection = ConnectionStatus::Connecting;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let transport = Arc::new(
                    boot_in_process(db_path, safe_mode, notify_tx)
                        .await
                        .map_err(|e| e.to_string())?,
                );
                super::ephemeral::advertise(&transport).await;
                let client = UiClient::new(transport.clone(), viewport.clone());
                let snapshot = fetch_initial_snapshot_with_backoff(&client).await;
                let recovery = crate::transport::recovery_notice(&transport).await;
                Ok((transport, snapshot, recovery, viewport))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((transport, snapshot_res, recovery, viewport)) => {
                        if let Session::Desktop(desktop) = &mut this.session {
                            desktop.transport = Some(transport);
                        }
                        if viewport.has_changed().unwrap_or(false) {
                            this.refresh_snapshot(cx);
                        } else {
                            this.apply_snapshot_result(snapshot_res, cx);
                        }
                        if let Some(message) = recovery {
                            this.push_toast(message, true, cx);
                        }
                    }
                    Err(err) => {
                        this.connection = ConnectionStatus::Error(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn on_fallback_enter(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.connect_from_fallback(cx);
        }
    }

    pub fn connect_from_fallback(&mut self, cx: &mut Context<Self>) {
        let Session::Desktop(desktop) = &mut self.session else {
            return;
        };
        let Some(input) = desktop.fallback_endpoint_input.as_ref() else {
            return;
        };
        let raw = input.read(cx).value().trim().to_owned();
        let endpoint = EndpointKind::from_input(&raw);
        let client = match desktop.transport.as_deref() {
            Some(UiTransport::Remote { client, .. }) => Arc::clone(client),
            _ => Arc::new(NachoClient::new()),
        };
        desktop.mode = LaunchMode::Remote(endpoint.clone());
        desktop.transport = Some(Arc::new(UiTransport::Remote {
            client,
            endpoint: endpoint.clone(),
        }));
        if let Some(tx) = &desktop.ws_target_tx {
            let _ = tx.send(endpoint);
        }
        self.refresh_snapshot(cx);
    }
}

fn render_fallback_connect(
    desktop: &Desktop,
    app: &NachoApp,
    endpoint: &EndpointKind,
    window: &mut Window,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let palette = app.palette;
    let mut panel = v_flex()
        .w(px(420.))
        .p_6()
        .gap_4()
        .rounded(px(14.))
        .bg(palette.card)
        .child(render_fallback_header(app, palette))
        .child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child(format!("Endpoint ({})", endpoint.display_url())),
        );
    if let Some(input) = desktop.fallback_endpoint_input.as_ref() {
        panel = panel.child(render_fallback_form(app, input, window, cx));
    }

    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(palette.canvas)
        .text_color(palette.text)
        .p_6()
        .child(panel)
}

fn render_fallback_header(app: &NachoApp, palette: NachoPalette) -> impl IntoElement {
    let dot_color = match &app.connection {
        ConnectionStatus::Connected => palette.active_fg,
        ConnectionStatus::Connecting => palette.pending_fg,
        ConnectionStatus::Disconnected => palette.muted,
        ConnectionStatus::Error(_) => palette.failed_fg,
    };
    let status_text = match &app.connection {
        ConnectionStatus::Connected => "Connected (awaiting UI root)".to_owned(),
        other => other.summary(),
    };
    h_flex()
        .items_center()
        .gap_3()
        .child(img(app.logo_image.clone()).size(px(48.)).rounded(px(12.)))
        .child(
            v_flex()
                .gap_1()
                .min_w_0()
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.text)
                        .child("Nacho"),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .size(px(8.))
                                .rounded(px(99.))
                                .flex_shrink_0()
                                .bg(dot_color),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.muted)
                                .truncate()
                                .child(status_text),
                        ),
                ),
        )
}

fn render_fallback_form(
    app: &NachoApp,
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let connecting = matches!(app.connection, ConnectionStatus::Connecting);
    let label = if connecting { "Connecting" } else { "Connect" };
    let mut button = connection_button(
        "fallback-connect",
        (label, connecting),
        app.palette,
        window,
        cx,
    );
    if !connecting {
        button = button.on_click(cx.listener(|this, _, _, cx| this.connect_from_fallback(cx)));
    }
    h_flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).with_size(Size::Medium)),
        )
        .child(button)
}

async fn run_ws_listener(
    client: Arc<NachoClient>,
    mut target_rx: watch::Receiver<EndpointKind>,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
) {
    let notify = |event: WatchEvent<'_>| {
        let refresh = match event {
            WatchEvent::Connected | WatchEvent::Poll => true,
            WatchEvent::Frame(Message::Text(text)) => is_session_update(text),
            _ => false,
        };
        if refresh {
            let _ = notify_tx.send(RefreshSignal::Event(Instant::now()));
        }
    };
    loop {
        let target = target_rx.borrow_and_update().clone();
        let url = target.ws_url();
        let active = url.is_some() || matches!(target, EndpointKind::RemoteHttp { .. });
        let options = WatchOptions {
            retry: Duration::from_millis(500),
            max_retry: Duration::from_secs(5),
            poll: Duration::from_secs(3),
            poll_immediately: false,
        };
        tokio::select! {
            changed = target_rx.changed() => if changed.is_err() { break; },
            _ = notify_tx.closed() => break,
            _ = client.watch(url.as_deref(), options, notify), if active => break,
        }
    }
}

fn is_session_update(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw)
        .is_ok_and(|v| v["method"] == "session/update" || v["type"] == "ui_update")
}

#[cfg(test)]
mod tests {
    use super::is_session_update;

    #[test]
    fn is_session_update_recognizes_local_and_remote_pushes() {
        assert!(is_session_update(r#"{"method":"session/update"}"#));
        assert!(is_session_update(
            r#"{"type":"ui_update","update":{"kind":"patch"}}"#
        ));
        assert!(!is_session_update(r#"{"type":"pong"}"#));
        assert!(!is_session_update("{"));
    }
}
