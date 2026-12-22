mod drafts;
pub(crate) mod exits;
pub(crate) mod focus;
mod preview;
mod refresh_gate;
mod state;
mod sync;

pub use state::DropdownOpenOpts;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, FontWeight, Image, ImageFormat,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, RenderImage,
    StatefulInteractiveElement as _, Styled as _, Window, WindowDecorations, div, img, px,
};
use gpui_component::input::{Input, InputState, TextareaState};
use gpui_component::text::{TextViewState, TextViewStyle};
use gpui_component::{Icon, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::ui::{ComposerBinding, DropdownItem, SuggestGroup, UiNode, UiSnapshot};
use tokio::sync::{mpsc, watch};

use crate::assets::resolve_icon_path;
use crate::client::{DEFAULT_LOCAL_RPC_URL, EndpointKind, NachoClient};
use crate::lightbox::LightboxState;
use crate::media::{PendingFile, PendingImage};
use crate::render_chat_list::VirtualScrollEntry;
use crate::render_content::{build_markdown_style, escape_plain_html};
use crate::render_controls::connection_button;
use crate::suggest::SuggestPopup;
use crate::theme::{NachoPalette, NachoThemeMode};
use crate::transport::{LaunchMode, RefreshSignal, UiTransport};
use crate::ui_renderer::render_ui_root;

#[cfg(test)]
use self::sync::is_session_update;
use self::sync::run_ws_listener;

const NACHO_LOGO_BYTES: &[u8] = include_bytes!("../../../../assets/nacho-logo.png");
const NACHO_SPINNER_BYTES: &[u8] = include_bytes!("../../../../assets/nacho-spinner.webp");

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionStatus {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}

impl ConnectionStatus {
    pub fn summary(&self) -> String {
        match self {
            Self::Disconnected => "Offline".to_owned(),
            Self::Connecting => "Connecting...".to_owned(),
            Self::Connected => "Connected".to_owned(),
            Self::Error(err) => format!("Error: {err}"),
        }
    }
}

pub struct TextInputSpec<'a> {
    pub field_id: &'a str,
    pub placeholder: &'a str,
    pub initial_value: &'a str,
    pub masked: bool,
    pub service: &'a str,
    pub plugin_id: &'a str,
    pub submit_action: Option<&'a str>,
    pub change_action: Option<&'a str>,
}

pub struct ComposerSpec<'a> {
    pub field_id: &'a str,
    pub placeholder: &'a str,
    pub service: &'a str,
    pub plugin_id: &'a str,
    pub action_id: &'a str,
    pub submit_bindings: &'a [ComposerBinding],
}

type ModeSetup = (
    Option<Arc<UiTransport>>,
    Option<Entity<InputState>>,
    Option<watch::Sender<EndpointKind>>,
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragState {
    #[default]
    Idle,
    Armed,
}

#[derive(Debug, Clone)]
pub struct ToastItem {
    pub id: u64,
    pub message: String,
    pub is_danger: bool,
}

#[derive(Debug, Clone)]
pub struct ContextMenuState {
    pub id: String,
    pub position: Point<Pixels>,
    pub items: Vec<DropdownItem>,
}

struct CachedTextView {
    raw_text: String,
    is_markdown: bool,
    last_used: u64,
    entity: Entity<TextViewState>,
}

#[derive(Default)]
pub struct DropdownState {
    pub closing: Option<String>,
    pub mounted: bool,
    opener: Option<FocusHandle>,
    exit: Option<gpui::Task<()>>,
    pub id: Option<String>,
    pub cursor: crate::render_controls::DropdownCursor,
    pub focus: Option<FocusHandle>,
    search: Option<Entity<InputState>>,
}

pub struct NachoApp {
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub launch_mode: LaunchMode,
    pub transport: Option<Arc<UiTransport>>,
    pub connection: ConnectionStatus,
    pub ui: UiSnapshot,
    pub ui_root: Option<Arc<UiNode>>,
    preview: Option<preview::Preview>,
    pub frame_action: Option<String>,
    pub palette: NachoPalette,
    pub markdown_style: TextViewStyle,
    text_view_states: HashMap<String, CachedTextView>,
    text_view_tick: u64,
    pub virtual_scrolls: HashMap<String, VirtualScrollEntry>,
    pub split_ratios: HashMap<String, f32>,
    pub width_drag: Option<crate::render_layout::resize::WidthDrag>,
    pub pending_widths: HashMap<String, u16>,
    pub logo_image: Arc<Image>,
    pub spinner_image: Arc<Image>,
    pub spinner_frames: Option<Arc<RenderImage>>,
    pub text_inputs: HashMap<String, Entity<InputState>>,
    pub masked_text_inputs: HashSet<String>,
    pub activity: crate::atlas::Activity,
    pub text_playback: crate::render_anim::TextPlayback,
    pub layers: focus::Layers,
    pub drafts: drafts::Drafts,
    pub voice: crate::voice::Voice,
    pub composers: HashMap<String, Entity<TextareaState>>,
    pub composer_attachments: HashMap<String, Vec<PendingImage>>,
    pub composer_files: HashMap<String, Vec<PendingFile>>,
    pub composer_supports_attachments: HashMap<String, bool>,
    pub composer_scopes: HashMap<String, String>,
    pub composer_submits: HashSet<(String, String)>,
    pub composer_bindings: HashMap<String, Vec<ComposerBinding>>,
    pub composer_fields: HashMap<String, String>,
    pub composer_suggest: HashMap<String, Vec<SuggestGroup>>,
    pub suggest_popup: Option<SuggestPopup>,
    pub image_cache: HashMap<String, Arc<Image>>,
    pub remote_images: crate::remote_image::RemoteImageCache,
    pub lightbox: Option<LightboxState>,
    next_attachment_id: u64,
    pub disclosures: HashMap<String, bool>,
    pub disclosure_epochs: HashMap<String, u64>,
    pub collapsing_disclosures: HashMap<String, u64>,
    pub dropdown: DropdownState,
    pub dropdown_group: HashMap<String, Option<String>>,
    pub open_context_menu: Option<ContextMenuState>,
    last_system_titlebar: Option<bool>,
    pub window_drag: DragState,
    pub button_layout: gpui::WindowButtonLayout,
    pub focus_handle: FocusHandle,
    pub fallback_endpoint_input: Option<Entity<InputState>>,
    ws_target_tx: Option<watch::Sender<EndpointKind>>,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
    snapshot_gen: Arc<AtomicU64>,
    applied_gen: u64,
    synced_version: Arc<AtomicU64>,
    pub pending_actions: HashSet<String>,
    pub pending_since: HashMap<String, Instant>,
    pub live_pending_actions: HashSet<String>,
    pub pending_toggles: HashMap<String, bool>,
    pub exits: exits::Exits,
    pub toasts: Vec<ToastItem>,
    pub(super) next_toast_id: u64,
}

impl NachoApp {
    pub fn new(
        runtime: Arc<tokio::runtime::Runtime>,
        launch_mode: LaunchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let mut app = Self::build_initial(runtime, &launch_mode, &notify_tx, window, cx);
        let listener = cx.listener(Self::capture_key);
        let keys = cx.intercept_keystrokes(listener);
        cx.on_release(move |_, _| drop(keys)).detach();
        cx.observe_button_layout_changed(window, |this, _, cx| this.refresh_button_layout(cx))
            .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_button_layout(cx);
            } else {
                if this.width_drag.take().is_some() {
                    cx.notify();
                }
                this.cancel_lightbox_gesture(cx);
            }
        })
        .detach();
        app.spawn_refresh_loop(notify_rx, cx);
        app.begin_initial_sync(launch_mode, cx);
        app
    }

    fn refresh_button_layout(&mut self, cx: &mut Context<Self>) {
        let layout = crate::titlebar::desktop_layout(cx);
        if layout != self.button_layout {
            self.button_layout = layout;
            cx.notify();
        }
    }

    fn build_initial(
        runtime: Arc<tokio::runtime::Runtime>,
        launch_mode: &LaunchMode,
        notify_tx: &mpsc::UnboundedSender<RefreshSignal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (logo_image, spinner_image, spinner_frames) = load_brand_images();
        let (transport, fallback_endpoint_input, ws_target_tx) =
            setup_mode_transport(&runtime, launch_mode, notify_tx, window, cx);
        let (focus_handle, palette) = init_focus_and_palette(window, cx);
        Self {
            runtime, launch_mode: launch_mode.clone(), transport,
            connection: ConnectionStatus::Connecting, ui: UiSnapshot::default(), ui_root: None,
            preview: None, frame_action: None, palette,
            markdown_style: build_markdown_style(palette),
            text_view_states: HashMap::new(), text_view_tick: 0,
            virtual_scrolls: HashMap::new(), split_ratios: HashMap::new(),
            width_drag: None, pending_widths: HashMap::new(),
            logo_image, spinner_image, spinner_frames,
            text_inputs: HashMap::new(), masked_text_inputs: HashSet::new(),
            activity: Default::default(), text_playback: Default::default(),
            layers: Default::default(), drafts: Default::default(), voice: Default::default(),
            composers: HashMap::new(), composer_attachments: HashMap::new(),
            composer_files: HashMap::new(), composer_supports_attachments: HashMap::new(),
            composer_scopes: HashMap::new(), composer_submits: HashSet::new(),
            composer_bindings: HashMap::new(), composer_fields: HashMap::new(),
            composer_suggest: HashMap::new(), suggest_popup: None,
            image_cache: HashMap::new(),
            remote_images: crate::remote_image::RemoteImageCache::new(),
            lightbox: None, next_attachment_id: 1,
            disclosures: HashMap::new(), disclosure_epochs: HashMap::new(),
            collapsing_disclosures: HashMap::new(), dropdown: DropdownState::default(),
            dropdown_group: HashMap::new(), open_context_menu: None,
            last_system_titlebar: None, window_drag: DragState::Idle,
            button_layout: crate::titlebar::desktop_layout(cx),
            focus_handle, fallback_endpoint_input, ws_target_tx,
            notify_tx: notify_tx.clone(), snapshot_gen: Arc::new(AtomicU64::new(0)),
            applied_gen: 0, synced_version: Arc::new(AtomicU64::new(0)),
            pending_actions: HashSet::new(), pending_since: HashMap::new(),
            live_pending_actions: HashSet::new(), pending_toggles: HashMap::new(),
            exits: exits::Exits::default(), toasts: Vec::new(), next_toast_id: 1,
        }
    }
}

fn init_focus_and_palette(
    window: &mut Window,
    cx: &mut Context<NachoApp>,
) -> (FocusHandle, NachoPalette) {
    let focus_handle = cx.focus_handle();
    focus_handle.focus(window, cx);
    (focus_handle, NachoPalette::for_mode(NachoThemeMode::Dark))
}

pub fn resolve_theme_mode(snapshot: &UiSnapshot) -> NachoThemeMode {
    match snapshot.theme.mode.as_deref().map(str::trim) {
        Some(m) if m.eq_ignore_ascii_case("light") => NachoThemeMode::Light,
        _ => NachoThemeMode::Dark,
    }
}

fn load_brand_images() -> (Arc<Image>, Arc<Image>, Option<Arc<RenderImage>>) {
    let logo = Arc::new(Image::from_bytes(
        ImageFormat::Png,
        NACHO_LOGO_BYTES.to_vec(),
    ));
    let spinner = Arc::new(Image::from_bytes(
        ImageFormat::Webp,
        NACHO_SPINNER_BYTES.to_vec(),
    ));
    let spinner_frames = spinner
        .to_image_data(gpui::SvgRenderer::new(Arc::new(())))
        .ok();
    (logo, spinner, spinner_frames)
}

fn format_text_view_content(raw_text: &str, is_markdown: bool) -> std::borrow::Cow<'_, str> {
    if is_markdown {
        std::borrow::Cow::Borrowed(raw_text)
    } else {
        std::borrow::Cow::Owned(escape_plain_html(raw_text))
    }
}

impl NachoApp {
    fn sync_layers(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dropdown.mounted && (self.dropdown.id.is_some() || self.dropdown.closing.is_some())
        {
            cx.defer_in(window, |this, _, cx| {
                if !this.dropdown.mounted {
                    this.dropdown = DropdownState::default();
                    cx.notify();
                }
            });
        }
        if self.dropdown.id.is_none()
            && let Some(opener) = self.dropdown.opener.take()
            && opener.is_rendered(window)
        {
            opener.focus(window, cx);
        }
        self.activity.pause(
            visible
                || self.dropdown.id.is_some()
                || self.lightbox.is_some()
                || self.open_context_menu.is_some()
                || self.suggest_popup.is_some(),
        );
        self.layers.finish(window, &self.focus_handle);
    }
}

impl Render for NachoApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let want_server = self.ui.layout.use_system_titlebar.unwrap_or(false);
        if self.last_system_titlebar != Some(want_server) {
            self.last_system_titlebar = Some(want_server);
            window.request_decorations(if want_server {
                WindowDecorations::Server
            } else {
                WindowDecorations::Client
            });
        }
        let palette = self.palette;
        let now = Instant::now();
        self.exits
            .prune(self.ui_root.as_deref(), now, cx.reduce_motion());
        self.text_playback.begin_frame(now);
        self.drafts.active.clear();
        self.dropdown.mounted = false;
        let (content, overlays) = if let Some(root) = self.ui_root.clone() {
            render_ui_root(self, &root, palette, window, cx)
        } else {
            let fallback = match &self.launch_mode {
                LaunchMode::InProcess { .. } => {
                    render_in_process_splash(self, palette, window, cx).into_any_element()
                }
                LaunchMode::Remote(endpoint) => {
                    render_fallback_connect(self, endpoint, palette, window, cx).into_any_element()
                }
            };
            (fallback, Vec::new())
        };
        self.sync_voice(cx);
        let has_overlays = !overlays.is_empty();
        self.frame_action = None;
        let mut root = div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_root_key_down))
            .child(content)
            .children(overlays);
        if self.width_drag.is_some() {
            root = root.child(crate::render_layout::resize::drag_layer(cx));
        }
        root.text_style().font_fallbacks = Some(crate::theme::emoji::fallbacks());
        if let Some(menu) = self.open_context_menu.clone() {
            root = root.child(crate::render_layout::render_context_menu_overlay(
                &menu, palette, cx,
            ));
        }
        if let Some(lb) = &mut self.lightbox {
            let (layer, fresh) = self.layers.mount("image-lightbox", None, window, cx);
            if fresh {
                layer.start.focus(window, cx);
            }
            root = root.child(lb.render(palette, &layer, window, cx));
        }
        self.sync_layers(has_overlays, window, cx);
        if !self.toasts.is_empty() {
            root = root.child(render_toasts_overlay(&self.toasts, palette));
        }
        root
    }
}

fn render_toasts_overlay(toasts: &[ToastItem], palette: NachoPalette) -> impl IntoElement {
    let cards: Vec<_> = toasts
        .iter()
        .map(|toast| {
            let icon_name = if toast.is_danger {
                "circle-alert"
            } else {
                "check"
            };
            let icon_color = if toast.is_danger {
                palette.failed_fg
            } else {
                palette.active_fg
            };
            h_flex()
                .items_center()
                .gap_2()
                .max_w(px(420.))
                .px_3()
                .py_2()
                .rounded(px(10.))
                .bg(palette.card)
                .border_1()
                .border_color(palette.floating_edge)
                .shadow_lg()
                .child(
                    Icon::empty()
                        .path(resolve_icon_path(icon_name))
                        .size(px(14.))
                        .text_color(icon_color)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_xs()
                        .text_color(palette.text)
                        .child(toast.message.clone()),
                )
        })
        .collect();
    v_flex()
        .absolute()
        .bottom(px(20.))
        .right(px(20.))
        .items_end()
        .gap_2()
        .children(cards)
}

fn setup_mode_transport(
    runtime: &tokio::runtime::Runtime,
    launch_mode: &LaunchMode,
    notify_tx: &mpsc::UnboundedSender<RefreshSignal>,
    window: &mut Window,
    cx: &mut Context<NachoApp>,
) -> ModeSetup {
    let LaunchMode::Remote(endpoint) = launch_mode else {
        return (None, None, None);
    };
    let initial_url = endpoint.display_url().to_owned();
    let input = cx.new(|cx| {
        let mut state = InputState::new(window, cx).placeholder(DEFAULT_LOCAL_RPC_URL);
        state.set_value(initial_url, window, cx);
        state
    });
    cx.subscribe_in(&input, window, NachoApp::on_fallback_enter)
        .detach();
    let client = Arc::new(NachoClient::for_remote(endpoint));
    let transport = Arc::new(UiTransport::Remote {
        client: Arc::clone(&client),
        endpoint: endpoint.clone(),
    });
    let (ws_target_tx, ws_target_rx) = watch::channel(endpoint.clone());
    runtime.spawn(run_ws_listener(client, ws_target_rx, notify_tx.clone()));
    (Some(transport), Some(input), Some(ws_target_tx))
}

fn render_startup_error_banner(err: &str, palette: NachoPalette) -> impl IntoElement {
    v_flex()
        .w_full()
        .p_3()
        .gap_2()
        .rounded(px(10.))
        .bg(palette.failed_bg)
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .child(
                    Icon::empty()
                        .path(resolve_icon_path("circle-alert"))
                        .size(px(14.))
                        .text_color(palette.failed_fg)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette.failed_fg)
                        .child("Startup failed"),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.text)
                .child(err.to_owned()),
        )
}

fn render_in_process_splash(
    app: &NachoApp,
    palette: NachoPalette,
    window: &mut Window,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let mut card = v_flex()
        .items_center()
        .gap_3()
        .max_w(px(360.))
        .child(img(app.logo_image.clone()).size(px(64.)).rounded(px(16.)))
        .child(
            div()
                .text_lg()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text)
                .child("Nacho"),
        );

    if let ConnectionStatus::Error(err) = &app.connection {
        card = card
            .child(render_startup_error_banner(err, palette))
            .child(
                connection_button("in-process-retry", ("Retry", false), palette, window, cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.refresh_snapshot(cx);
                    })),
            );
    } else {
        card = card.child(div().text_xs().text_color(palette.muted).child("Starting..."));
    }

    v_flex()
        .size_full()
        .items_center()
        .justify_center()
        .bg(palette.canvas)
        .text_color(palette.text)
        .p_6()
        .child(card)
}

fn render_fallback_connect(
    app: &NachoApp,
    endpoint: &EndpointKind,
    palette: NachoPalette,
    window: &mut Window,
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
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
    if let Some(input) = app.fallback_endpoint_input.as_ref() {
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_light_and_dark_theme_modes_from_snapshot() {
        let mut snap = UiSnapshot::default();
        assert_eq!(resolve_theme_mode(&snap), NachoThemeMode::Dark);
        snap.theme.mode = Some("light".to_owned());
        assert_eq!(resolve_theme_mode(&snap), NachoThemeMode::Light);
        snap.theme.mode = Some(" LIGHT ".to_owned());
        assert_eq!(resolve_theme_mode(&snap), NachoThemeMode::Light);
        snap.theme.mode = Some("dark".to_owned());
        assert_eq!(resolve_theme_mode(&snap), NachoThemeMode::Dark);
    }

    #[test]
    fn detects_session_update_notifications() {
        assert!(is_session_update(
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1"}}"#
        ));
        assert!(!is_session_update(
            r#"{"jsonrpc":"2.0","method":"other/event","params":{}}"#
        ));
        assert!(!is_session_update("not-json"));
    }

    #[test]
    fn spinner_webp_decodes_as_multi_frame_animation() {
        let image = Image::from_bytes(ImageFormat::Webp, NACHO_SPINNER_BYTES.to_vec());
        let render = image.to_image_data(gpui::SvgRenderer::new(Arc::new(())));
        assert!(render.is_ok());
        if let Ok(data) = render {
            assert_eq!(data.frame_count(), 60);
        }
    }
}
