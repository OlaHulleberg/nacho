#[cfg(feature = "desktop")]
mod desktop;
mod drafts;
#[cfg(feature = "desktop")]
mod ephemeral;
pub(crate) mod exits;
pub(crate) mod focus;
mod preview;
mod refresh_gate;
mod state;
mod sync;
#[cfg(feature = "desktop")]
mod uploads;

pub use state::DropdownOpenOpts;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    Context, Entity, FocusHandle, FontWeight, Image, ImageFormat, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Point, Render, RenderImage,
    StatefulInteractiveElement as _, Styled as _, Window, WindowDecorations, div, img, px,
};
use gpui_component::input::{InputState, TextareaState};
use gpui_component::text::{TextViewState, TextViewStyle};
use gpui_component::{Icon, h_flex, v_flex};
use nacho_contracts::ui::{ComposerBinding, DropdownItem, SuggestGroup, UiNode, UiSnapshot};

pub(crate) use self::refresh_gate::RefreshSignal;
use self::refresh_gate::RefreshState;
use crate::UiBackend;
use crate::assets::resolve_icon_path;
use crate::backend::UiClient;
use crate::layers;
use crate::lightbox::LightboxState;
use crate::media::{PendingFile, PendingImage};
use crate::render_chat_list::VirtualScrollEntry;
use crate::render_content::{build_markdown_style, escape_plain_html};
use crate::render_controls::connection_button;
use crate::render_layout::responsive::Viewport;
use crate::suggest::SuggestPopup;
use crate::theme::{NachoPalette, NachoThemeMode};
use crate::ui_renderer::render_ui_root;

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

#[cfg(feature = "desktop")]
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

enum Session {
    Injected(Arc<dyn UiBackend>),
    #[cfg(feature = "desktop")]
    Desktop(desktop::Desktop),
}

impl Session {
    fn button_layout(&self, _cx: &gpui::App) -> gpui::WindowButtonLayout {
        match self {
            Self::Injected(_) => crate::titlebar::EMPTY,
            #[cfg(feature = "desktop")]
            Self::Desktop(_) => crate::titlebar::desktop_layout(_cx),
        }
    }
}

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
    pub(crate) cursor: crate::render_controls::DropdownCursor,
    pub focus: Option<FocusHandle>,
    search: Option<Entity<InputState>>,
}

#[derive(Default)]
pub(crate) struct PopupMenus {
    pub(crate) hold: crate::render_controls::hold_menu::Hold,
    pub(crate) context: Option<ContextMenuState>,
}

pub struct NachoApp {
    pub runtime: Arc<tokio::runtime::Runtime>,
    session: Session,
    refresh: RefreshState,
    pub connection: ConnectionStatus,
    pub ui: UiSnapshot,
    #[cfg(feature = "desktop")]
    ephemeral: ephemeral::Presentation,
    pub ui_root: Option<Arc<UiNode>>,
    pub(crate) previews: preview::Previews,
    pub frame_action: Option<String>,
    pub palette: NachoPalette,
    pub markdown_style: TextViewStyle,
    text_view_states: HashMap<String, CachedTextView>,
    text_view_tick: u64,
    pub virtual_scrolls: HashMap<String, VirtualScrollEntry>,
    pub(crate) pane_state: crate::render_layout::responsive::PaneState,
    pub split_ratios: HashMap<String, f32>,
    pub(crate) width_drag: Option<crate::render_layout::resize::WidthDrag>,
    pub pending_widths: HashMap<String, u16>,
    pub logo_image: Arc<Image>,
    pub spinner_image: Arc<Image>,
    pub spinner_frames: std::cell::OnceCell<Option<Arc<RenderImage>>>,
    first_frame: Option<Arc<dyn UiBackend>>,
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
    pub(crate) menus: PopupMenus,
    last_system_titlebar: Option<bool>,
    pub window_drag: DragState,
    pub button_layout: gpui::WindowButtonLayout,
    pub focus_handle: FocusHandle,
    pub pending_actions: HashSet<String>,
    pub pending_since: HashMap<String, Instant>,
    pub live_pending_actions: HashSet<String>,
    pub exits: exits::Exits,
    pub toasts: Vec<ToastItem>,
    pub(super) next_toast_id: u64,
}

impl NachoApp {
    pub fn with_backend(
        runtime: Arc<tokio::runtime::Runtime>,
        backend: Arc<dyn UiBackend>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::theme::apply_gpui_theme(NachoThemeMode::Dark, cx);
        let app = Self::mount(runtime, Session::Injected(backend), window, cx);
        app.request_update();
        app
    }

    pub fn with_backend_and_snapshot(
        runtime: Arc<tokio::runtime::Runtime>,
        backend: Arc<dyn UiBackend>,
        snapshot: UiSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let app = Self::mount_seeded(
            runtime,
            Session::Injected(backend),
            Some(snapshot),
            window,
            cx,
        );
        app.request_update();
        app
    }

    pub fn with_session_action(
        mut self,
        label: impl Into<gpui::SharedString>,
        icon: &'static str,
        on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> Self {
        let on_click = std::rc::Rc::new(on_click);
        let label = label.into();
        let index = self.pane_state.session_actions.len();
        self.pane_state
            .session_actions
            .push(Box::new(move |palette| {
                let click = on_click.clone();
                h_flex()
                    .id(("session-action", index))
                    .focusable()
                    .tab_stop(true)
                    .role(gpui::Role::Button)
                    .aria_label(label.clone())
                    .cursor_pointer()
                    .flex_shrink_0()
                    .h(px(48.))
                    .px(px(14.))
                    .gap_2()
                    .text_sm()
                    .text_color(palette.muted)
                    .hover(move |s| s.bg(palette.hover))
                    .focus_visible(move |s| s.shadow(vec![palette.ring()]))
                    .child(crate::render_controls::render_ui_icon(
                        icon,
                        18.,
                        palette.muted,
                    ))
                    .child(div().min_w_0().truncate().child(label.clone()))
                    .on_click(move |event, window, cx| click(event, window, cx))
                    .into_any_element()
            }));
        self
    }

    pub(crate) fn has_session_actions(&self) -> bool {
        !self.pane_state.session_actions.is_empty()
    }

    pub(crate) fn session_actions(&self) -> impl Iterator<Item = gpui::AnyElement> + '_ {
        self.pane_state
            .session_actions
            .iter()
            .map(|render| render(self.palette))
    }

    pub(crate) fn backend(&self) -> Option<UiClient> {
        let backend: Arc<dyn UiBackend> = match &self.session {
            Session::Injected(backend) => backend.clone(),
            #[cfg(feature = "desktop")]
            Session::Desktop(desktop) => desktop.transport.clone()?,
        };
        Some(UiClient::new(backend, self.refresh.viewport.subscribe()))
    }

    fn injected_backend(&self) -> Option<&Arc<dyn UiBackend>> {
        match &self.session {
            Session::Injected(backend) => Some(backend),
            #[cfg(feature = "desktop")]
            Session::Desktop(_) => None,
        }
    }

    pub(crate) fn supports_file_uploads(&self) -> bool {
        self.injected_backend().is_none()
    }

    fn mount(
        runtime: Arc<tokio::runtime::Runtime>,
        session: Session,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::mount_seeded(runtime, session, None, window, cx)
    }

    fn mount_seeded(
        runtime: Arc<tokio::runtime::Runtime>,
        session: Session,
        snapshot: Option<UiSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (refresh, notify_rx) = RefreshState::new();
        let mut app = Self::build_initial(runtime, session, refresh, window, cx);
        app.refresh
            .viewport
            .send_replace(Viewport::of(window, &app).breakpoint());
        cx.observe_window_bounds(window, |this, window, _| this.sync_viewport(window))
            .detach();
        let listener = cx.listener(Self::capture_key);
        let keys = cx.intercept_keystrokes(listener);
        cx.on_release(move |this, _| {
            drop(keys);
            this.keyboard(false);
        })
        .detach();
        cx.on_focus_lost(window, |this, window, cx| {
            this.keyboard(false);
            if this.pane_state.viewport.single_pane()
                && this.focus_handle.is_rendered(window)
                && let Some(target) = window.focus_lost_restore_target(cx)
            {
                target.focus(window, cx);
            }
        })
        .detach();
        cx.observe_button_layout_changed(window, |this, _, cx| this.refresh_button_layout(cx))
            .detach();
        app.first_frame = app.injected_backend().cloned();
        if let Some(snapshot) = snapshot {
            app.apply_snapshot_result(Ok(snapshot), cx);
        }
        app.observe_activity(window, cx);
        app.spawn_refresh_loop(notify_rx, cx);
        app
    }

    fn observe_activity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(mut updates) = self.injected_backend().and_then(|b| b.updates()) {
            let task = cx.spawn_in(window, async move |this, cx| {
                while updates.changed().await.is_ok() {
                    if this.update_in(cx, |app, _, _| app.request_update()).is_err() {
                        break;
                    }
                }
            });
            cx.on_release(move |_, _| drop(task)).detach();
        }
        if let Some(mut activity) = self.injected_backend().and_then(|b| b.window_activity()) {
            self.refresh.window_active = *activity.borrow_and_update();
            let task = cx.spawn_in(window, async move |this, cx| {
                while activity.changed().await.is_ok() {
                    let active = *activity.borrow_and_update();
                    let result = this.update_in(cx, |app, window, cx| {
                        if app.refresh.window_active != active {
                            app.window_activity(active, window, cx);
                        }
                    });
                    if result.is_err() {
                        break;
                    }
                }
            });
            cx.on_release(move |_, _| drop(task)).detach();
            return;
        }
        cx.observe_window_activation(window, |this, window, cx| {
            this.window_activity(window.is_window_active(), window, cx);
        })
        .detach();
        if self.injected_backend().is_some() {
            cx.observe_window_visibility(window, |this, visibility, window, cx| {
                this.window_activity(visibility.is_visible(), window, cx);
            })
            .detach();
        }
    }

    fn sync_viewport(&mut self, window: &Window) {
        let next = Viewport::of(window, self).breakpoint();
        if *self.refresh.viewport.borrow() != next {
            self.refresh.viewport.send_replace(next);
            self.invalidate_snapshot();
        }
    }

    fn window_activity(&mut self, active: bool, window: &Window, cx: &mut Context<Self>) {
        let resumed = active && !self.refresh.window_active;
        self.refresh.window_active = active;
        self.keyboard(active && self.any_text_input_focused(window, cx));
        if active {
            if resumed && self.injected_backend().is_some() {
                self.request_update();
            }
            self.refresh_button_layout(cx);
        } else {
            if self.ui_root.is_some() && self.injected_backend().is_some() {
                self.refresh.interrupt.send_replace(());
            }
            if self.width_drag.take().is_some() {
                cx.notify();
            }
            self.menus.hold.dismiss(cx);
            self.cancel_lightbox_gesture(cx);
            self.cancel_drawer_gesture(cx);
        }
    }

    fn keyboard(&self, visible: bool) {
        if let Some(backend) = self.injected_backend() {
            backend.keyboard(visible);
        }
    }

    fn request_update(&self) {
        let _ = self
            .refresh
            .notify_tx
            .send(RefreshSignal::Event(Instant::now()));
    }

    fn refresh_button_layout(&mut self, cx: &mut Context<Self>) {
        let layout = self.session.button_layout(cx);
        if layout != self.button_layout {
            self.button_layout = layout;
            cx.notify();
        }
    }

    fn build_initial(
        runtime: Arc<tokio::runtime::Runtime>,
        session: Session,
        refresh: RefreshState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (focus_handle, palette) = init_focus_and_palette(window, cx);
        Self {
            runtime,
            button_layout: session.button_layout(cx),
            session,
            refresh,
            connection: ConnectionStatus::Connecting,
            ui: UiSnapshot::default(),
            #[cfg(feature = "desktop")]
            ephemeral: Default::default(),
            ui_root: None,
            previews: preview::Previews::default(),
            frame_action: None,
            palette,
            markdown_style: build_markdown_style(palette),
            text_view_states: HashMap::new(),
            text_view_tick: 0,
            virtual_scrolls: HashMap::new(),
            pane_state: Default::default(),
            split_ratios: HashMap::new(),
            width_drag: None,
            pending_widths: HashMap::new(),
            logo_image: BRAND_LOGO.clone(),
            first_frame: None,
            spinner_image: SPINNER_IMAGE.clone(),
            spinner_frames: Default::default(),
            text_inputs: HashMap::new(),
            masked_text_inputs: HashSet::new(),
            activity: Default::default(),
            text_playback: Default::default(),
            layers: Default::default(),
            drafts: Default::default(),
            voice: Default::default(),
            composers: HashMap::new(),
            composer_attachments: HashMap::new(),
            composer_files: HashMap::new(),
            composer_supports_attachments: HashMap::new(),
            composer_scopes: HashMap::new(),
            composer_suggest: HashMap::new(),
            suggest_popup: None,
            image_cache: HashMap::new(),
            remote_images: crate::remote_image::RemoteImageCache::new(),
            lightbox: None,
            next_attachment_id: 1,
            disclosures: HashMap::new(),
            disclosure_epochs: HashMap::new(),
            collapsing_disclosures: HashMap::new(),
            dropdown: DropdownState::default(),
            dropdown_group: HashMap::new(),
            menus: Default::default(),
            last_system_titlebar: None,
            window_drag: DragState::Idle,
            focus_handle,
            pending_actions: HashSet::new(),
            pending_since: HashMap::new(),
            live_pending_actions: HashSet::new(),
            exits: exits::Exits::default(),
            toasts: Vec::new(),
            next_toast_id: 1,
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

static SPINNER_IMAGE: std::sync::LazyLock<Arc<Image>> = std::sync::LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Webp,
        NACHO_SPINNER_BYTES.to_vec(),
    ))
});

pub static BRAND_LOGO: std::sync::LazyLock<Arc<Image>> = std::sync::LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        NACHO_LOGO_BYTES.to_vec(),
    ))
});

pub fn ui_viewport_for_window(window: &Window) -> nacho_contracts::ui::UiViewport {
    Viewport::from_window(window, Default::default()).breakpoint()
}

fn format_text_view_content(raw_text: &str, is_markdown: bool) -> std::borrow::Cow<'_, str> {
    if is_markdown {
        std::borrow::Cow::Borrowed(raw_text)
    } else {
        std::borrow::Cow::Owned(escape_plain_html(raw_text))
    }
}

impl NachoApp {
    fn sync_decorations(&mut self, window: &mut Window) {
        let want_server = self.ui.layout.use_system_titlebar.unwrap_or(false);
        if self.injected_backend().is_none() && self.last_system_titlebar != Some(want_server) {
            self.last_system_titlebar = Some(want_server);
            window.request_decorations(if want_server {
                WindowDecorations::Server
            } else {
                WindowDecorations::Client
            });
        }
    }

    fn connection_banner(
        &self,
        palette: NachoPalette,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        if self.injected_backend().is_some()
            && self.ui_root.is_some()
            && let ConnectionStatus::Error(message) = &self.connection
        {
            return Some(
                div()
                    .absolute()
                    .top_0()
                    .w_full()
                    .p_2()
                    .bg(palette.failed_bg)
                    .text_xs()
                    .text_color(palette.failed_fg)
                    .id("retry-connection")
                    .role(gpui::Role::Button)
                    .aria_label(format!("{message}. Retry"))
                    .child(format!("{message} · Tap to retry"))
                    .on_click(cx.listener(|app, _, _, cx| app.refresh_snapshot(cx))),
            );
        }
        None
    }

    fn on_root_mouse_down(
        &mut self,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gpui::MouseButton::Navigate(direction) = event.button else {
            return;
        };
        let handled = match direction {
            gpui::NavigationDirection::Back => self.navigate_back_inner(false, window, cx),
            gpui::NavigationDirection::Forward => self.navigate_forward(window, cx),
        };
        if handled {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    fn finish_root(&self, mut root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root = root.children(
            self.connection_banner(self.palette, cx)
                .map(|el| gpui::deferred(el).with_priority(layers::CONNECTION_BANNER_PRIORITY)),
        );
        if !self.toasts.is_empty() {
            let toasts = render_toasts_overlay(&self.toasts, self.palette, self.pane_state.viewport);
            root = root.child(gpui::deferred(toasts).with_priority(layers::TOASTS_PRIORITY));
        }
        root.children(self.overlay_mouse_capture(cx))
    }

    fn overlay_mouse_capture(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        self.navigation_blocked().then(|| {
            let capture = div()
                .absolute()
                .inset_0()
                .capture_any_mouse_down(cx.listener(Self::on_root_mouse_down));
            gpui::deferred(capture).with_priority(layers::TOASTS_PRIORITY + 1)
        })
    }

    fn sync_layers(&mut self, visible: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pane_state.overlay_visible = visible;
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
                || self.menus.hold.active()
                || self.menus.context.is_some()
                || self.suggest_popup.is_some(),
        );
        self.layers.finish(window, &self.focus_handle);
    }

    fn begin_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_viewport(window);
        self.sync_decorations(window);
        let now = Instant::now();
        self.exits
            .prune(self.ui_root.as_deref(), now, cx.reduce_motion());
        self.text_playback.begin_frame(now);
        self.exits.handoffs.begin_frame();
        self.drafts.active.clear();
        self.dropdown.mounted = false;
        self.menus.hold.mounted = false;
        #[cfg(feature = "desktop")]
        self.ephemeral.begin_frame();
    }

    fn signal_first_frame(&mut self) {
        if self.ui_root.is_some()
            && let Some(backend) = self.first_frame.take()
        {
            backend.first_frame_rendered();
        }
    }

    fn render_content(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (gpui::AnyElement, Vec<gpui::AnyElement>) {
        if let Some(root) = self.ui_root.clone() {
            render_ui_root(self, &root, self.palette, window, cx)
        } else {
            let fallback = match &self.session {
                #[cfg(feature = "desktop")]
                Session::Desktop(desktop) => desktop.render_startup(self, window, cx),
                _ => render_startup(self, self.palette, window, cx).into_any_element(),
            };
            (fallback, Vec::new())
        }
    }
}

impl Render for NachoApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.begin_frame(window, cx);
        let palette = self.palette;
        let (content, overlays) = self.render_content(window, cx);
        self.signal_first_frame();
        if !self.menus.hold.mounted {
            self.menus.hold = Default::default();
        }
        #[cfg(feature = "desktop")]
        self.sync_voice(cx);
        #[cfg(feature = "desktop")]
        self.ephemeral.end_frame(cx);
        let has_overlays = !overlays.is_empty();
        self.frame_action = None;
        let mut root =
            div()
                .relative()
                .size_full()
                .track_focus(&self.focus_handle)
                .capture_any_mouse_down(cx.listener(Self::on_root_mouse_down))
                .on_key_down(cx.listener(Self::on_root_key_down))
                .child(content)
                .children(overlays)
                .children(self.previews.indicator(palette).map(|el| {
                    gpui::deferred(el).with_priority(layers::PREVIEW_INDICATOR_PRIORITY)
                }));
        if self.width_drag.is_some() {
            root = root.child(
                gpui::deferred(crate::render_layout::resize::drag_layer(cx))
                    .with_priority(layers::WIDTH_DRAG_PRIORITY),
            );
        }
        root.text_style().font_fallbacks = Some(crate::theme::emoji::fallbacks());
        if let Some(menu) = self.menus.context.clone() {
            let menu = crate::render_layout::render_context_menu_overlay(
                &menu,
                palette,
                cx,
                self.pane_state.viewport,
            );
            root = root.child(gpui::deferred(menu).with_priority(layers::CONTEXT_MENU_PRIORITY));
        }
        if let Some(lb) = &mut self.lightbox {
            let (layer, fresh) = self.layers.mount("image-lightbox", None, window, cx);
            if fresh {
                layer.start.focus(window, cx);
            }
            root = root.child(
                gpui::deferred(lb.render(palette, &layer, window, cx))
                    .with_priority(layers::LIGHTBOX_PRIORITY),
            );
        }
        self.sync_layers(has_overlays, window, cx);
        self.finish_root(root, cx)
    }
}

fn render_toasts_overlay(
    toasts: &[ToastItem],
    palette: NachoPalette,
    viewport: Viewport,
) -> impl IntoElement {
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
    let overlay = v_flex().absolute().items_end().gap_2().children(cards);
    if viewport.single_pane() {
        overlay
            .top(px(50.))
            .right(px(10.))
            .max_w(px(viewport.popup_width()))
    } else {
        overlay.bottom(px(20.)).right(px(20.))
    }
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

fn render_startup(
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
        card = card.child(render_startup_error_banner(err, palette)).child(
            connection_button("in-process-retry", ("Retry", false), palette, window, cx).on_click(
                cx.listener(|this, _, _, cx| {
                    this.refresh_snapshot(cx);
                }),
            ),
        );
        card = card.children(app.session_actions());
    } else {
        card = card.child(div().text_xs().text_color(palette.muted).child(
            if app.refresh.applied_gen > 0 {
                "Reconnecting…"
            } else {
                "Connecting…"
            },
        ));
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
