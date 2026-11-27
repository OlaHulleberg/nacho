use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    AppContext as _, Context, Entity, Image, ImageFormat, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Window, div,
};
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{h_flex, v_flex};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use nacho_contracts::llm::ModelConfig;
use nacho_contracts::session::ForkSessionReq;
use nacho_contracts::ui::{UiActionReq, UiSlot, UiSurface};

use crate::client::{
    ClientError, DEFAULT_CF_BASE_URL, DEFAULT_CF_SESSION_ID, DEFAULT_LOCAL_RPC_URL, EndpointKind,
    HostSnapshot, NachoClient,
};
use crate::inspector::render_inspector;
use crate::sidebar::render_sidebar;
use crate::state::{AppViewState, ConnectionStatus, InspectorTab, project_timeline};
use crate::theme::{NachoPalette, apply_gpui_theme_with_patch};
use crate::timeline::render_timeline;
use crate::ui_renderer::render_ui_surface;

const NACHO_LOGO_BYTES: &[u8] = include_bytes!("../../../assets/nacho-logo.png");
static SESSION_COUNTER: AtomicU64 = AtomicU64::new(1);

pub struct NachoApp {
    pub view: AppViewState,
    pub client: Arc<NachoClient>,
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub logo_image: Arc<Image>,
    pub prompt_input: Entity<TextareaState>,
    pub endpoint_input: Entity<InputState>,
    pub cf_session_input: Entity<InputState>,
    _prompt_sub: Subscription,
}

impl NachoApp {
    pub fn new(
        runtime: Arc<tokio::runtime::Runtime>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder("Ask Nacho to write or execute code...")
        });
        let endpoint_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("http://127.0.0.1:7420/rpc");
            state.set_value(DEFAULT_LOCAL_RPC_URL, window, cx);
            state
        });
        let cf_session_input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("Cloudflare session id");
            state.set_value(DEFAULT_CF_SESSION_ID, window, cx);
            state
        });
        let _prompt_sub = cx.subscribe_in(&prompt_input, window, Self::on_prompt_event);
        let logo_image = Arc::new(Image::from_bytes(
            ImageFormat::Png,
            NACHO_LOGO_BYTES.to_vec(),
        ));

        let mut app = Self {
            view: AppViewState::default(),
            client: Arc::new(NachoClient::new()),
            runtime,
            logo_image,
            prompt_input,
            endpoint_input,
            cf_session_input,
            _prompt_sub,
        };
        app.refresh_all(cx);
        app
    }

    fn on_prompt_event(
        &mut self,
        _: &Entity<TextareaState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
            self.send_prompt(window, cx);
        }
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.view.theme_mode = self.view.theme_mode.toggle();
        apply_gpui_theme_with_patch(self.view.theme_mode, &self.view.ui.theme, cx);
        cx.notify();
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.view.sidebar_toggle = self.view.sidebar_toggle.toggle();
        cx.notify();
    }

    pub fn toggle_connection_drawer(&mut self, cx: &mut Context<Self>) {
        self.view.connection_drawer = self.view.connection_drawer.toggle();
        cx.notify();
    }

    pub fn close_inspector(&mut self, cx: &mut Context<Self>) {
        self.view.inspector_toggle = crate::state::PanelToggle::Closed;
        cx.notify();
    }

    pub fn toggle_or_select_inspector(&mut self, tab: InspectorTab, cx: &mut Context<Self>) {
        if self.view.inspector_toggle.is_open() && self.view.inspector_tab == tab {
            self.view.inspector_toggle = crate::state::PanelToggle::Closed;
        } else {
            self.view.inspector_tab = tab;
            self.view.inspector_toggle = crate::state::PanelToggle::Open;
        }
        cx.notify();
    }

    pub fn set_inspector_tab(&mut self, tab: InspectorTab, cx: &mut Context<Self>) {
        self.view.inspector_tab = tab;
        self.view.inspector_toggle = crate::state::PanelToggle::Open;
        cx.notify();
    }

    pub fn select_workspace_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.view.selected_workspace_file = Some(path);
        cx.notify();
    }

    pub fn switch_endpoint_mode(
        &mut self,
        local: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if local {
            self.view.endpoint = EndpointKind::default_local();
            self.endpoint_input.update(cx, |state, cx| {
                state.set_value(DEFAULT_LOCAL_RPC_URL, window, cx);
            });
        } else {
            self.view.endpoint = EndpointKind::default_cloudflare();
            self.endpoint_input.update(cx, |state, cx| {
                state.set_value(DEFAULT_CF_BASE_URL, window, cx);
            });
        }
        self.view.connection = ConnectionStatus::Disconnected;
        self.view.status_notice = None;
        cx.notify();
    }

    pub fn apply_endpoint_and_refresh(&mut self, cx: &mut Context<Self>) {
        let url = self.endpoint_input.read(cx).value().trim().to_owned();
        let cf_session = self.cf_session_input.read(cx).value().trim().to_owned();
        self.view.endpoint = match &self.view.endpoint {
            EndpointKind::Local(_) => EndpointKind::Local(fallback(url, DEFAULT_LOCAL_RPC_URL)),
            EndpointKind::Cloudflare { .. } => EndpointKind::Cloudflare {
                base_url: fallback(url, DEFAULT_CF_BASE_URL),
                session_id: fallback(cf_session, DEFAULT_CF_SESSION_ID),
            },
        };
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let preferred = self.view.selected_session_id.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some("Connecting...".to_owned());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let _ = client.initialize(&endpoint).await?;
                client.fetch_snapshot(&endpoint, preferred).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let preferred = self.view.selected_session_id.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some("Syncing...".to_owned());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                client.fetch_snapshot(&endpoint, preferred).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn select_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        self.view.selected_session_id = Some(session_id);
        self.refresh_all(cx);
    }

    pub fn create_new_session(&mut self, cx: &mut Context<Self>) {
        let seq = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let id = format!("session-{seq}");
        let title = format!("Nacho Session #{seq}");
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some("Creating session...".to_owned());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let meta = client.create_session(&endpoint, &id, &title).await?;
                client.fetch_snapshot(&endpoint, Some(meta.id)).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn fork_selected_session(&mut self, cx: &mut Context<Self>) {
        let Some(source_session_id) = self.view.selected_session_id.clone() else {
            return;
        };
        let seq = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let new_session_id = format!("fork-{seq}");
        let req = ForkSessionReq {
            source_session_id,
            new_session_id: new_session_id.clone(),
            title: format!("Fork #{seq}"),
            up_to_seq: None,
        };
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some("Forking session...".to_owned());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let meta = client.fork_session(&endpoint, req).await?;
                client.fetch_snapshot(&endpoint, Some(meta.id)).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn send_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = self.prompt_input.read(cx).value().trim().to_owned();
        if prompt.is_empty() || self.view.busy_label.is_some() {
            return;
        }
        self.prompt_input.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        self.submit_prompt_text(prompt, cx);
    }

    pub fn submit_prompt_text(&mut self, prompt: String, cx: &mut Context<Self>) {
        if prompt.trim().is_empty() || self.view.busy_label.is_some() {
            return;
        }
        let target_session = self.view.selected_session_id.clone();
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let model = self.current_model_config();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some("Running turn...".to_owned());
        self.view.status_notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let session_id = ensure_session_id(&client, &endpoint, target_session).await?;
                let _ = client
                    .send_prompt(&endpoint, &session_id, &prompt, model)
                    .await?;
                client.fetch_snapshot(&endpoint, Some(session_id)).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn resume_selected_session(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.view.selected_session_id.clone() else {
            return;
        };
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some("Resuming...".to_owned());
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let _ = client.resume_session(&endpoint, &session_id).await?;
                client.fetch_snapshot(&endpoint, Some(session_id)).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn unload_plugin(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let preferred = self.view.selected_session_id.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some(format!("Unloading {plugin_id}..."));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                client.unload_plugin(&endpoint, &plugin_id).await?;
                client.fetch_snapshot(&endpoint, preferred).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn reload_plugin(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let preferred = self.view.selected_session_id.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some(format!("Reloading {plugin_id}..."));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                client.reload_plugin(&endpoint, &plugin_id, "").await?;
                client.fetch_snapshot(&endpoint, preferred).await
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                this.apply_snapshot_result(result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn dispatch_ui_action(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        let client = Arc::clone(&self.client);
        let endpoint = self.view.endpoint.clone();
        let preferred = self.view.selected_session_id.clone();
        let runtime = Arc::clone(&self.runtime);

        self.view.busy_label = Some(format!("Running {}...", req.action_id));
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let action_res = client
                    .dispatch_ui_action(&endpoint, &req)
                    .await
                    .map_err(ClientError::Network)?;
                let snapshot = client.fetch_snapshot(&endpoint, preferred).await?;
                Ok((snapshot, action_res.message))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                this.view.busy_label = None;
                match result {
                    Ok((snapshot, notice)) => {
                        this.apply_snapshot_result(Ok(snapshot), cx);
                        if notice.is_some() {
                            this.view.status_notice = notice;
                        }
                    }
                    Err(err) => this.apply_snapshot_result(Err(err), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_snapshot_result(
        &mut self,
        result: Result<HostSnapshot, ClientError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(snapshot) => {
                self.view.connection = ConnectionStatus::Connected;
                self.view.status_notice = None;
                self.view.sessions = snapshot.sessions;
                self.view.selected_session_id = snapshot.selected_session_id;
                self.view.timeline = project_timeline(&snapshot.events);
                self.view.kernel_status = snapshot.kernel_status;
                self.view.workspace_files = snapshot.workspace_files;
                self.view.ui = snapshot.ui;
                self.view.reconcile_workspace_selection();
                self.view.reconcile_ui_selection();
                apply_gpui_theme_with_patch(self.view.theme_mode, &self.view.ui.theme, cx);
            }
            Err(err) => {
                self.view.connection = ConnectionStatus::Error(err.to_string());
            }
        }
    }

    fn current_model_config(&self) -> ModelConfig {
        ModelConfig {
            provider: self.view.model_provider.clone(),
            model: self.view.model_name.clone(),
            base_url: None,
            api_key: None,
            max_tokens: None,
        }
    }
}

impl Render for NachoApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette =
            NachoPalette::for_mode(self.view.theme_mode).apply_patch(&self.view.ui.theme);
        let mut middle = h_flex().flex_1().min_h_0().w_full();
        if self.view.sidebar_visible() {
            middle = middle.child(render_sidebar(self, palette, cx));
        }
        middle = middle.child(render_center_pane(self, palette, cx));
        if self.view.inspector_visible() {
            middle = middle.child(render_inspector(self, palette, cx));
        }
        let mut root = v_flex()
            .size_full()
            .bg(palette.canvas)
            .text_color(palette.text)
            .child(middle);
        if self.view.status_bar_visible() {
            root = root.child(render_status_bar(self, palette, cx));
        }
        root
    }
}

fn render_center_pane(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let top_surfaces = app
        .view
        .surfaces_for_slot(|slot| matches!(slot, UiSlot::TopBar));
    let mut pane = v_flex().flex_1().h_full().min_w_0().bg(palette.canvas);
    if !top_surfaces.is_empty() {
        pane = pane.child(render_top_bar(&top_surfaces, palette, cx));
    }
    let main_content = match app.view.main_replacement_surface() {
        Some(surface) => render_main_plugin_surface(surface, palette, cx).into_any_element(),
        None => render_timeline(app, palette, cx).into_any_element(),
    };
    pane.child(main_content)
}

fn render_top_bar(
    surfaces: &[&UiSurface],
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let mut children = Vec::with_capacity(surfaces.len());
    for surface in surfaces {
        children.push(render_ui_surface(surface, palette, cx));
    }
    h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .px_4()
        .py_2()
        .bg(palette.panel)
        .border_b_1()
        .border_color(palette.border)
        .children(children)
}

fn render_main_plugin_surface(
    surface: &UiSurface,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    div()
        .id("main-plugin-scroll")
        .flex_1()
        .min_h_0()
        .overflow_y_scrollbar()
        .p_5()
        .bg(palette.canvas)
        .child(render_ui_surface(surface, palette, cx))
}

fn render_status_bar(
    app: &NachoApp,
    palette: NachoPalette,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let surfaces = app
        .view
        .surfaces_for_slot(|slot| matches!(slot, UiSlot::StatusBar));
    let mut children = Vec::with_capacity(surfaces.len());
    for surface in surfaces {
        children.push(render_ui_surface(surface, palette, cx));
    }
    h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_3()
        .px_4()
        .py_1p5()
        .bg(palette.panel)
        .border_t_1()
        .border_color(palette.border)
        .children(children)
}

async fn ensure_session_id(
    client: &NachoClient,
    endpoint: &EndpointKind,
    existing: Option<String>,
) -> Result<String, ClientError> {
    if let Some(id) = existing {
        return Ok(id);
    }
    let seq = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
    let id = format!("session-{seq}");
    let meta = client
        .create_session(endpoint, &id, &format!("Nacho Session #{seq}"))
        .await?;
    Ok(meta.id)
}

async fn run_on_tokio<T: Send + 'static>(
    runtime: &tokio::runtime::Runtime,
    fut: impl Future<Output = Result<T, ClientError>> + Send + 'static,
) -> Result<T, ClientError> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    runtime.spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx.await
        .unwrap_or_else(|_| Err(ClientError::Network("background task dropped".to_owned())))
}

fn fallback(value: String, default_value: &str) -> String {
    if value.is_empty() {
        default_value.to_owned()
    } else {
        value
    }
}
