use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use gpui::{
    App, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, FocusHandle,
    Focusable as _, FollowMode, FontWeight, Image, ImageFormat, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, PathPromptOptions, Pixels, Point, Render,
    Styled as _, Window, WindowDecorations, div, img, px,
};
use gpui_component::button::{Button, ButtonVariants as _};
use gpui_component::input::{Input, InputEvent, InputState, TextareaState};
use gpui_component::text::{TextViewState, TextViewStyle};
use gpui_component::{Disableable as _, Sizable as _, Size, h_flex, v_flex};
use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::ui::{DropdownItem, UiActionReq, UiNode, UiSnapshot};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::client::{ClientError, DEFAULT_LOCAL_RPC_URL, EndpointKind, NachoClient};
use crate::media::{self, LightboxEntry, LightboxState, MAX_ATTACHMENTS_PER_MESSAGE, PendingImage};
use crate::render_chat_list::{
    VirtualScrollEntry, VirtualSyncOutcome, sync_virtual_scrolls, take_virtual_scrolls,
};
use crate::render_content::{build_markdown_style, escape_plain_html};
use crate::theme::{NachoPalette, NachoThemeMode, apply_gpui_theme_with_patch};
use crate::transport::{LaunchMode, RefreshSignal, UiTransport, boot_in_process};
use crate::ui_renderer::render_ui_root;

const NACHO_LOGO_BYTES: &[u8] = include_bytes!("../../../assets/nacho-logo.png");
const NACHO_SPINNER_BYTES: &[u8] = include_bytes!("../../../assets/nacho-spinner.webp");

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

#[derive(Debug, Clone, PartialEq, Eq)]
enum WsTarget {
    LocalWs(String),
    PollRemote,
}

pub struct TextInputSpec<'a> {
    pub field_id: &'a str,
    pub placeholder: &'a str,
    pub initial_value: &'a str,
    pub masked: bool,
    pub service: &'a str,
    pub plugin_id: &'a str,
    pub submit_action: Option<&'a str>,
}

pub struct ComposerSpec<'a> {
    pub field_id: &'a str,
    pub placeholder: &'a str,
    pub service: &'a str,
    pub plugin_id: &'a str,
    pub action_id: &'a str,
}

type ModeSetup = (
    Option<Arc<UiTransport>>,
    Option<Entity<InputState>>,
    Option<watch::Sender<Option<WsTarget>>>,
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragState {
    #[default]
    Idle,
    Armed,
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

pub struct NachoApp {
    pub runtime: Arc<tokio::runtime::Runtime>,
    pub launch_mode: LaunchMode,
    pub transport: Option<Arc<UiTransport>>,
    pub connection: ConnectionStatus,
    pub ui: UiSnapshot,
    pub ui_root: Option<Arc<UiNode>>,
    pub palette: NachoPalette,
    pub markdown_style: TextViewStyle,
    text_view_states: HashMap<String, CachedTextView>,
    text_view_tick: u64,
    pub virtual_scrolls: HashMap<String, VirtualScrollEntry>,
    pub split_ratios: HashMap<String, f32>,
    pub logo_image: Arc<Image>,
    pub spinner_image: Arc<Image>,
    pub text_inputs: HashMap<String, Entity<InputState>>,
    pub masked_text_inputs: HashSet<String>,
    pub composers: HashMap<String, Entity<TextareaState>>,
    pub composer_attachments: HashMap<String, Vec<PendingImage>>,
    pub composer_supports_attachments: HashMap<String, bool>,
    pub image_cache: HashMap<String, Arc<Image>>,
    pub remote_images: crate::remote_image::RemoteImageCache,
    pub lightbox: Option<LightboxState>,
    next_attachment_id: u64,
    pub disclosures: HashMap<String, bool>,
    pub disclosure_epochs: HashMap<String, u64>,
    pub collapsing_disclosures: HashMap<String, u64>,
    pub open_dropdown: Option<String>,
    pub dropdown_search: Option<(String, Entity<InputState>)>,
    pub dropdown_group: HashMap<String, Option<String>>,
    pub open_context_menu: Option<ContextMenuState>,
    stream_target: String,
    stream_total_chars: usize,
    stream_shown_chars: usize,
    stream_anim_active: bool,
    last_system_titlebar: Option<bool>,
    pub window_drag: DragState,
    pub focus_handle: FocusHandle,
    pub fallback_endpoint_input: Option<Entity<InputState>>,
    ws_target_tx: Option<watch::Sender<Option<WsTarget>>>,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
    snapshot_gen: Arc<AtomicU64>,
    applied_gen: u64,
    action_in_flight: Arc<AtomicU64>,
}

impl NachoApp {
    pub fn new(
        runtime: Arc<tokio::runtime::Runtime>,
        launch_mode: LaunchMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (notify_tx, notify_rx) = mpsc::unbounded_channel();
        let (logo_image, spinner_image) = load_brand_images();
        let (transport, fallback_endpoint_input, ws_target_tx) =
            setup_mode_transport(&runtime, &launch_mode, &notify_tx, window, cx);
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let palette = NachoPalette::for_mode(NachoThemeMode::Dark);
        let mut app = Self {
            runtime,
            launch_mode: launch_mode.clone(),
            transport,
            connection: ConnectionStatus::Connecting,
            ui: UiSnapshot::default(),
            ui_root: None,
            palette,
            markdown_style: build_markdown_style(palette),
            text_view_states: HashMap::new(),
            text_view_tick: 0,
            virtual_scrolls: HashMap::new(),
            split_ratios: HashMap::new(),
            logo_image,
            spinner_image,
            text_inputs: HashMap::new(),
            masked_text_inputs: HashSet::new(),
            composers: HashMap::new(),
            composer_attachments: HashMap::new(),
            composer_supports_attachments: HashMap::new(),
            image_cache: HashMap::new(),
            remote_images: crate::remote_image::RemoteImageCache::new(),
            lightbox: None,
            next_attachment_id: 1,
            disclosures: HashMap::new(),
            disclosure_epochs: HashMap::new(),
            collapsing_disclosures: HashMap::new(),
            open_dropdown: None,
            dropdown_search: None,
            dropdown_group: HashMap::new(),
            open_context_menu: None,
            stream_target: String::new(),
            stream_total_chars: 0,
            stream_shown_chars: 0,
            stream_anim_active: false,
            last_system_titlebar: None,
            window_drag: DragState::Idle,
            focus_handle,
            fallback_endpoint_input,
            ws_target_tx,
            notify_tx,
            snapshot_gen: Arc::new(AtomicU64::new(0)),
            applied_gen: 0,
            action_in_flight: Arc::new(AtomicU64::new(0)),
        };
        app.spawn_refresh_loop(notify_rx, cx);
        app.begin_initial_sync(launch_mode, cx);
        app
    }

    fn begin_initial_sync(&mut self, launch_mode: LaunchMode, cx: &mut Context<Self>) {
        match launch_mode {
            LaunchMode::InProcess { db_path, safe_mode } => {
                self.start_in_process_boot(db_path, safe_mode, cx)
            }
            LaunchMode::Remote(_) => self.refresh_snapshot(cx),
        }
    }

    fn start_in_process_boot(
        &mut self,
        db_path: Option<PathBuf>,
        safe_mode: bool,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let notify_tx = self.notify_tx.clone();
        self.connection = ConnectionStatus::Connecting;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                let transport = Arc::new(boot_in_process(db_path, safe_mode, notify_tx).await?);
                let snapshot = transport.get_ui_snapshot().await;
                Ok((transport, snapshot))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((transport, snapshot_res)) => {
                        this.transport = Some(transport);
                        this.apply_snapshot_result(snapshot_res, cx);
                    }
                    Err(err) => {
                        this.connection = ConnectionStatus::Error(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_fallback_enter(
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
        let Some(input) = self.fallback_endpoint_input.as_ref() else {
            return;
        };
        let raw = input.read(cx).value().trim().to_owned();
        let endpoint = EndpointKind::from_input(&raw);
        let client = match self.transport.as_deref() {
            Some(UiTransport::Remote { client, .. }) => Arc::clone(client),
            _ => Arc::new(NachoClient::new()),
        };
        self.launch_mode = LaunchMode::Remote(endpoint.clone());
        self.transport = Some(Arc::new(UiTransport::Remote {
            client,
            endpoint: endpoint.clone(),
        }));
        if let Some(tx) = &self.ws_target_tx {
            let _ = tx.send(ws_target_for(&endpoint));
        }
        self.refresh_snapshot(cx);
    }

    pub fn refresh_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some(transport) = self.transport.as_ref().map(Arc::clone) else {
            if let LaunchMode::InProcess { db_path, safe_mode } = self.launch_mode.clone() {
                self.start_in_process_boot(db_path, safe_mode, cx);
            }
            return;
        };
        let runtime = Arc::clone(&self.runtime);
        let seq = self.snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;

        if self.ui_root.is_none() {
            self.connection = ConnectionStatus::Connecting;
            cx.notify();
        }

        cx.spawn(async move |this, cx| {
            let result =
                run_on_tokio(&runtime, async move { transport.get_ui_snapshot().await }).await;
            let _ = this.update(cx, |this, cx| {
                if this.apply_snapshot_if_newer(seq, result, cx) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn dispatch_ui_action(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        if req.service == "client.clipboard" {
            if let Some(text) = req.payload.get("text").and_then(Value::as_str) {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
            }
            return;
        }
        if matches!(
            req.action_id.as_str(),
            "send_prompt" | "send_quick_prompt" | "select_session" | "new_thread"
        ) {
            self.arm_chat_follow();
        }
        let Some(transport) = self.transport.as_ref().map(Arc::clone) else {
            return;
        };
        let runtime = Arc::clone(&self.runtime);
        let snapshot_gen = Arc::clone(&self.snapshot_gen);
        let action_in_flight = Arc::clone(&self.action_in_flight);
        let notify_tx = self.notify_tx.clone();
        let suppresses_burst = !matches!(
            req.action_id.as_str(),
            "send_prompt" | "send_quick_prompt" | "resume" | "sign_in"
        );
        if suppresses_burst {
            action_in_flight.fetch_add(1, Ordering::SeqCst);
        }

        cx.spawn(async move |this, cx| {
            let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let result = run_on_tokio(&runtime, async move {
                let res = transport.dispatch_ui_action(&req).await;
                let snap = match res {
                    Ok(_) => transport.get_ui_snapshot().await,
                    Err(err) => Err(err),
                };
                if suppresses_burst {
                    let _ = notify_tx.send(RefreshSignal::ActionFinished);
                    action_in_flight.fetch_sub(1, Ordering::SeqCst);
                }
                snap
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if this.apply_snapshot_if_newer(seq, result, cx) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn collect_field_values(&self, field_ids: &[String], cx: &App) -> Map<String, Value> {
        let mut fields = Map::new();
        for field_id in field_ids {
            if let Some(input) = self.text_inputs.get(field_id) {
                let val = input.read(cx).value().to_string();
                fields.insert(field_id.clone(), Value::String(val));
            } else if let Some(composer) = self.composers.get(field_id) {
                let val = composer.read(cx).value().to_string();
                fields.insert(field_id.clone(), Value::String(val));
            }
        }
        fields
    }

    pub fn clear_composer_fields(
        &mut self,
        field_ids: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for field_id in field_ids {
            if let Some(composer) = self.composers.get(field_id) {
                composer.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
            }
            self.composer_attachments.remove(field_id);
        }
    }

    pub fn collect_composer_images(&self, field_ids: &[String]) -> Vec<ImageAttachment> {
        let mut out = Vec::new();
        for field_id in field_ids {
            if let Some(items) = self.composer_attachments.get(field_id) {
                out.extend(items.iter().map(|item| item.attachment.clone()));
            }
        }
        out
    }

    pub fn composer_allows_images(&self, field_ids: &[String]) -> bool {
        field_ids
            .iter()
            .all(|id| self.composer_supports_attachments.get(id).copied().unwrap_or(false))
    }

    pub fn next_image_id(&mut self) -> String {
        let seq = self.next_attachment_id;
        self.next_attachment_id = self.next_attachment_id.wrapping_add(1);
        format!("img_{seq}")
    }

    pub fn attach_pending_image(
        &mut self,
        field_id: &str,
        pending: PendingImage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self
            .composer_attachments
            .entry(field_id.to_owned())
            .or_default();
        if list.len() >= MAX_ATTACHMENTS_PER_MESSAGE {
            return;
        }
        let token = media::inline_token_for(&pending.attachment);
        self.image_cache
            .insert(pending.attachment.id.clone(), pending.image.clone());
        list.push(pending);
        if let Some(composer) = self.composers.get(field_id).cloned() {
            composer.update(cx, |state, cx| {
                let _ = state.replace_with_token(token, window, cx);
            });
        }
        cx.notify();
    }

    pub fn handle_composer_paste(
        &mut self,
        field_id: &str,
        clipboard: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut consumed = false;
        for entry in clipboard.entries() {
            match entry {
                ClipboardEntry::Image(source) => {
                    let id = self.next_image_id();
                    if let Some(pending) = media::from_clipboard_image(source, id) {
                        self.attach_pending_image(field_id, pending, window, cx);
                        consumed = true;
                    }
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    if self.attach_image_paths(field_id, &paths.0, window, cx) > 0 {
                        consumed = true;
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        consumed
    }

    pub fn attach_image_paths(
        &mut self,
        field_id: &str,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> usize {
        let mut attached = 0;
        for path in paths {
            let id = self.next_image_id();
            if let Some(pending) = media::from_path(path, id) {
                self.attach_pending_image(field_id, pending, window, cx);
                attached += 1;
            }
        }
        attached
    }

    pub fn prompt_attach_images(
        &mut self,
        field_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach images".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.attach_image_paths(&field_id, &paths, window, cx);
                });
            }
        })
        .detach();
    }

    pub fn remove_composer_image(
        &mut self,
        field_id: &str,
        attachment_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(items) = self.composer_attachments.get_mut(field_id) {
            items.retain(|item| item.attachment.id != attachment_id);
        }
        if let Some(composer) = self.composers.get(field_id).cloned() {
            composer.update(cx, |state, cx| {
                media::strip_token_id(state, attachment_id, window, cx);
            });
        }
        cx.notify();
    }

    pub fn open_composer_lightbox_by_id(
        &mut self,
        field_id: &str,
        attachment_id: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(items) = self.composer_attachments.get(field_id) else {
            return;
        };
        let entries: Vec<LightboxEntry> = items
            .iter()
            .map(|item| LightboxEntry {
                name: item.attachment.name.clone(),
                size_bytes: item.attachment.size_bytes,
                image: item.image.clone(),
            })
            .collect();
        if let Some(idx) = items
            .iter()
            .position(|item| item.attachment.id == attachment_id)
        {
            self.open_lightbox(entries, idx, cx);
        }
    }

    pub fn open_lightbox(
        &mut self,
        images: Vec<LightboxEntry>,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if images.is_empty() {
            return;
        }
        self.open_dropdown = None;
        self.open_context_menu = None;
        self.lightbox = Some(LightboxState {
            index: index.min(images.len() - 1),
            images,
        });
        cx.notify();
    }

    pub fn close_lightbox(&mut self, cx: &mut Context<Self>) {
        if self.lightbox.take().is_some() {
            cx.notify();
        }
    }

    pub fn step_lightbox(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(state) = self.lightbox.as_mut() else {
            return;
        };
        if state.images.len() <= 1 {
            return;
        }
        let len = state.images.len() as isize;
        let next = (state.index as isize + delta).rem_euclid(len);
        state.index = next as usize;
        cx.notify();
    }

    pub fn cached_attachment_image(&mut self, attachment: &ImageAttachment) -> Option<Arc<Image>> {
        if let Some(existing) = self.image_cache.get(&attachment.id) {
            return Some(existing.clone());
        }
        let decoded = media::decode_attachment_image(attachment)?;
        self.image_cache
            .insert(attachment.id.clone(), decoded.clone());
        Some(decoded)
    }

    pub fn clear_masked_fields(
        &self,
        field_ids: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for field_id in field_ids {
            if self.masked_text_inputs.contains(field_id)
                && let Some(entity) = self.text_inputs.get(field_id)
            {
                entity.update(cx, |state, cx| {
                    state.set_value("", window, cx);
                });
            }
        }
    }

    pub fn cached_text_view(
        &mut self,
        key: &str,
        raw_text: &str,
        is_markdown: bool,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        self.text_view_tick = self.text_view_tick.wrapping_add(1);
        let tick = self.text_view_tick;
        if let Some(entry) = self.text_view_states.get_mut(key)
            && entry.is_markdown == is_markdown
        {
            entry.last_used = tick;
            if entry.raw_text != raw_text {
                entry.raw_text = raw_text.to_owned();
                let content = format_text_view_content(raw_text, is_markdown);
                entry.entity.update(cx, |s, cx| s.set_text(&content, cx));
            }
            return entry.entity.clone();
        }
        self.evict_stale_text_views();
        let content = format_text_view_content(raw_text, is_markdown);
        let entity = cx.new(|cx| {
            if is_markdown {
                TextViewState::markdown(&content, cx)
            } else {
                TextViewState::html(&content, cx)
            }
        });
        if content.len() > 4096 {
            cx.observe(&entity, |_, _, cx| cx.notify()).detach();
        }
        self.text_view_states.insert(
            key.to_owned(),
            CachedTextView {
                raw_text: raw_text.to_owned(),
                is_markdown,
                last_used: tick,
                entity: entity.clone(),
            },
        );
        entity
    }

    fn evict_stale_text_views(&mut self) {
        if self.text_view_states.len() < 384 {
            return;
        }
        let mut ticks: Vec<u64> = self
            .text_view_states
            .values()
            .map(|entry| entry.last_used)
            .collect();
        ticks.sort_unstable();
        let cutoff = ticks[ticks.len() / 2];
        self.text_view_states
            .retain(|_, entry| entry.last_used >= cutoff);
    }

    pub fn arm_chat_follow(&mut self) {
        for entry in self.virtual_scrolls.values() {
            if entry.data.metrics.mode == nacho_contracts::ui::ScrollMode::VirtualizedTail {
                entry.state.set_follow_mode(FollowMode::Tail);
                entry.state.scroll_to_end();
            }
        }
    }

    pub fn is_disclosure_open(&self, id: &str, default_open: bool) -> bool {
        self.disclosures.get(id).copied().unwrap_or(default_open)
    }

    pub fn disclosure_epoch(&self, id: &str) -> u64 {
        self.disclosure_epochs.get(id).copied().unwrap_or(0)
    }

    pub fn is_disclosure_collapsing(&self, id: &str) -> bool {
        self.collapsing_disclosures.contains_key(id)
    }

    fn remeasure_visible_chat(&self) {
        for entry in self.virtual_scrolls.values() {
            let count = entry.state.item_count();
            if count == 0 {
                continue;
            }
            let top = entry.state.logical_scroll_top().item_ix;
            let (start, end) = if top >= count {
                (count.saturating_sub(32), count)
            } else {
                (top.saturating_sub(4), (top + 48).min(count))
            };
            if start < end {
                entry.state.remeasure_items(start..end);
            }
        }
    }

    pub fn toggle_disclosure(&mut self, id: &str, default_open: bool, cx: &mut Context<Self>) {
        let next = !self.is_disclosure_open(id, default_open);
        let epoch = self.disclosure_epoch(id).wrapping_add(1);
        self.disclosure_epochs.insert(id.to_owned(), epoch);
        self.disclosures.insert(id.to_owned(), next);
        if next {
            self.collapsing_disclosures.remove(id);
        } else {
            self.collapsing_disclosures.insert(id.to_owned(), epoch);
            let target_id = id.to_owned();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(145))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    if this.collapsing_disclosures.get(&target_id) == Some(&epoch) {
                        this.collapsing_disclosures.remove(&target_id);
                        this.remeasure_visible_chat();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.remeasure_visible_chat();
        cx.notify();
    }

    pub fn smooth_stream_text(&mut self, incoming: &str, cx: &mut Context<Self>) -> String {
        if incoming != self.stream_target {
            if incoming.starts_with(&self.stream_target) {
                let added = incoming[self.stream_target.len()..].chars().count();
                self.stream_total_chars += added;
            } else {
                self.stream_shown_chars = 0;
                self.stream_total_chars = incoming.chars().count();
            }
            self.stream_target = incoming.to_owned();
        }
        let total = self.stream_total_chars;
        if self.stream_shown_chars >= total {
            self.stream_shown_chars = total;
            return self.stream_target.clone();
        }
        if !self.stream_anim_active {
            self.stream_anim_active = true;
            self.spawn_stream_ticker(cx);
        }
        take_char_prefix(&self.stream_target, self.stream_shown_chars)
    }

    fn spawn_stream_ticker(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(16))
                    .await;
                let keep_going = this.update(cx, |this, cx| {
                    let total = this.stream_total_chars;
                    if this.stream_shown_chars >= total {
                        this.stream_anim_active = false;
                        return false;
                    }
                    let remaining = total - this.stream_shown_chars;
                    let step = (remaining / 4).clamp(2, 24).min(remaining);
                    this.stream_shown_chars += step;
                    for entry in this.virtual_scrolls.values() {
                        if entry.data.metrics.mode == nacho_contracts::ui::ScrollMode::VirtualizedTail
                        {
                            let count = entry.data.rows.len();
                            if count > 0 {
                                entry
                                    .state
                                    .remeasure_items(count.saturating_sub(2)..count);
                            }
                        }
                    }
                    cx.notify();
                    if this.stream_shown_chars >= total {
                        this.stream_anim_active = false;
                        return false;
                    }
                    true
                });
                if !keep_going.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn toggle_dropdown(
        &mut self,
        id: String,
        searchable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_dropdown.as_deref() == Some(id.as_str()) {
            self.close_dropdown(cx);
            return;
        }
        self.open_dropdown = Some(id.clone());
        if searchable {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder("Search..."));
            cx.subscribe_in(&state, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                } else if matches!(event, InputEvent::Blur) {
                    let _ = this;
                }
            })
            .detach();
            state.update(cx, |input, cx| input.focus(window, cx));
            self.dropdown_search = Some((id, state));
        } else {
            self.dropdown_search = None;
        }
        cx.notify();
    }

    pub fn close_dropdown(&mut self, cx: &mut Context<Self>) {
        let had = self.open_dropdown.take().is_some();
        self.dropdown_search = None;
        if had {
            cx.notify();
        }
    }

    pub fn open_context_menu(
        &mut self,
        id: String,
        position: Point<Pixels>,
        items: Vec<DropdownItem>,
        cx: &mut Context<Self>,
    ) {
        self.open_dropdown = None;
        self.dropdown_search = None;
        self.open_context_menu = Some(ContextMenuState {
            id,
            position,
            items,
        });
        cx.notify();
    }

    pub fn close_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.open_context_menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn dropdown_search_entity(&self, id: &str) -> Option<Entity<InputState>> {
        self.dropdown_search
            .as_ref()
            .filter(|(owner, _)| owner == id)
            .map(|(_, entity)| entity.clone())
    }

    pub fn dropdown_query(&self, id: &str, cx: &App) -> String {
        self.dropdown_search_entity(id)
            .map(|entity| entity.read(cx).value().trim().to_ascii_lowercase())
            .unwrap_or_default()
    }

    pub fn dropdown_group_choice(&self, id: &str) -> Option<Option<&str>> {
        self.dropdown_group
            .get(id)
            .map(|group| group.as_deref())
    }

    pub fn set_dropdown_group(
        &mut self,
        id: String,
        group: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.dropdown_group.insert(id, group);
        cx.notify();
    }

    pub fn ensure_text_input(
        &mut self,
        spec: &TextInputSpec<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(existing) = self.text_inputs.get(spec.field_id) {
            return existing.clone();
        }
        let placeholder = spec.placeholder.to_owned();
        let initial_value = spec.initial_value.to_owned();
        let masked = spec.masked;
        if masked {
            self.masked_text_inputs.insert(spec.field_id.to_owned());
        }
        let state = cx.new(|cx| {
            let mut input = InputState::new(window, cx)
                .placeholder(placeholder)
                .masked(masked);
            if !initial_value.is_empty() {
                input.set_value(initial_value, window, cx);
            }
            input
        });
        if let Some(action_id) = spec.submit_action {
            let field_id = spec.field_id.to_owned();
            let service = spec.service.to_owned();
            let plugin_id = spec.plugin_id.to_owned();
            let action = action_id.to_owned();
            cx.subscribe_in(&state, window, move |this, entity, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let text = entity.read(cx).value().to_string();
                    if masked {
                        entity.update(cx, |s, cx| s.set_value("", window, cx));
                    }
                    let req = UiActionReq {
                        surface_id: field_id.clone(),
                        plugin_id: plugin_id.clone(),
                        service: service.clone(),
                        action_id: action.clone(),
                        payload: json!({ "value": text, "text": text, "field_id": field_id }),
                    };
                    this.dispatch_ui_action(req, cx);
                }
            })
            .detach();
        }
        self.text_inputs
            .insert(spec.field_id.to_owned(), state.clone());
        state
    }

    pub fn ensure_composer(
        &mut self,
        spec: &ComposerSpec<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some(existing) = self.composers.get(spec.field_id) {
            return existing.clone();
        }
        let placeholder = spec.placeholder.to_owned();
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder(placeholder)
        });
        let field_id = spec.field_id.to_owned();
        let service = spec.service.to_owned();
        let plugin_id = spec.plugin_id.to_owned();
        let action_id = spec.action_id.to_owned();
        cx.subscribe_in(&state, window, move |this, entity, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                let text = entity.read(cx).value().trim().to_owned();
                let ids = [field_id.clone()];
                let images = this.collect_composer_images(&ids);
                if text.is_empty() && images.is_empty() {
                    return;
                }
                if images.is_empty() || this.composer_allows_images(&ids) {
                    this.clear_composer_fields(&ids, window, cx);
                }
                let mut payload = Map::new();
                payload.insert("text".to_owned(), Value::String(text));
                if !images.is_empty()
                    && let Ok(val) = serde_json::to_value(&images)
                {
                    payload.insert("images".to_owned(), val);
                }
                let req = UiActionReq {
                    surface_id: field_id.clone(),
                    plugin_id: plugin_id.clone(),
                    service: service.clone(),
                    action_id: action_id.clone(),
                    payload: Value::Object(payload),
                };
                this.dispatch_ui_action(req, cx);
            }
        })
        .detach();
        self.composers
            .insert(spec.field_id.to_owned(), state.clone());
        state
    }

    fn spawn_refresh_loop(
        &self,
        mut notify_rx: mpsc::UnboundedReceiver<RefreshSignal>,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let snapshot_gen = Arc::clone(&self.snapshot_gen);
        let action_in_flight = Arc::clone(&self.action_in_flight);
        cx.spawn(async move |this, cx| {
            let min_gap = Duration::from_millis(24);
            let mut last_fetch: Option<Instant> = None;
            while let Some(first) = notify_rx.recv().await {
                let mut needs_refresh = first == RefreshSignal::Event;
                if let Some(prev) = last_fetch {
                    let elapsed = prev.elapsed();
                    if elapsed < min_gap {
                        cx.background_executor().timer(min_gap - elapsed).await;
                    }
                }
                while let Ok(sig) = notify_rx.try_recv() {
                    needs_refresh = sig == RefreshSignal::Event;
                }
                if !needs_refresh || action_in_flight.load(Ordering::SeqCst) > 0 {
                    continue;
                }
                let Ok(transport) = this.read_with(cx, |this, _| this.transport.clone()) else {
                    break;
                };
                let Some(transport) = transport else {
                    continue;
                };
                last_fetch = Some(Instant::now());
                let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let result =
                    run_on_tokio(&runtime, async move { transport.get_ui_snapshot().await }).await;
                if this
                    .update(cx, |this, cx| {
                        if this.apply_snapshot_if_newer(seq, result, cx) {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_snapshot_if_newer(
        &mut self,
        seq: u64,
        result: Result<UiSnapshot, ClientError>,
        cx: &mut Context<Self>,
    ) -> bool {
        if seq < self.applied_gen {
            return false;
        }
        self.applied_gen = seq;
        self.apply_snapshot_result(result, cx)
    }

    fn apply_snapshot_result(
        &mut self,
        result: Result<UiSnapshot, ClientError>,
        cx: &mut Context<Self>,
    ) -> bool {
        match result {
            Ok(mut snapshot) => {
                let mut next_root = snapshot.root.take();
                let next_scrolls = next_root
                    .as_mut()
                    .map(take_virtual_scrolls)
                    .unwrap_or_default();
                let theme_changed = self.ui_root.is_none() || self.ui.theme != snapshot.theme;
                let root_changed = self.ui_root.as_deref() != next_root.as_ref();
                let scroll_sync = sync_virtual_scrolls(&mut self.virtual_scrolls, next_scrolls);
                let meta_changed = self.ui.layout != snapshot.layout
                    || self.ui.surfaces != snapshot.surfaces
                    || self.ui.keybindings != snapshot.keybindings;
                if self.connection == ConnectionStatus::Connected
                    && !theme_changed
                    && !root_changed
                    && scroll_sync == VirtualSyncOutcome::Unchanged
                    && !meta_changed
                {
                    return false;
                }
                self.connection = ConnectionStatus::Connected;
                self.ui = snapshot;
                if theme_changed {
                    let mode = resolve_theme_mode(&self.ui);
                    self.palette = NachoPalette::for_mode(mode).apply_patch(&self.ui.theme);
                    self.markdown_style = build_markdown_style(self.palette);
                    apply_gpui_theme_with_patch(mode, &self.ui.theme, cx);
                }
                if scroll_sync == VirtualSyncOutcome::Reset {
                    self.text_view_states.clear();
                }
                if root_changed {
                    self.ui_root = next_root.map(Arc::new);
                }
                true
            }
            Err(err) => {
                let next = ConnectionStatus::Error(err.to_string());
                if self.connection == next {
                    return false;
                }
                self.connection = next;
                true
            }
        }
    }

    fn any_text_input_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.text_inputs
            .values()
            .any(|state| state.read(cx).focus_handle(cx).is_focused(window))
            || self
                .composers
                .values()
                .any(|state| state.read(cx).focus_handle(cx).is_focused(window))
    }

    fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if self.lightbox.is_some() {
            if key.eq_ignore_ascii_case("escape") {
                self.close_lightbox(cx);
            } else if key.eq_ignore_ascii_case("left") {
                self.step_lightbox(-1, cx);
            } else if key.eq_ignore_ascii_case("right") {
                self.step_lightbox(1, cx);
            }
            return;
        }
        if key.eq_ignore_ascii_case("escape") {
            if self.open_context_menu.is_some() {
                self.close_context_menu(cx);
                return;
            }
            if self.open_dropdown.is_some() {
                self.close_dropdown(cx);
                return;
            }
        }
        let input_focused = self.any_text_input_focused(window, cx);
        if let Some(binding) =
            crate::keybindings::match_keybinding(&self.ui.keybindings, key, mods, input_focused)
        {
            let req = UiActionReq {
                surface_id: binding.id.clone(),
                plugin_id: binding.plugin_id.clone(),
                service: binding.service.clone(),
                action_id: binding.action_id.clone(),
                payload: binding.payload.clone(),
            };
            self.dispatch_ui_action(req, cx);
        }
    }
}

pub fn resolve_theme_mode(snapshot: &UiSnapshot) -> NachoThemeMode {
    match snapshot.theme.mode.as_deref().map(str::trim) {
        Some(m) if m.eq_ignore_ascii_case("light") => NachoThemeMode::Light,
        _ => NachoThemeMode::Dark,
    }
}

fn load_brand_images() -> (Arc<Image>, Arc<Image>) {
    let logo = Arc::new(Image::from_bytes(
        ImageFormat::Png,
        NACHO_LOGO_BYTES.to_vec(),
    ));
    let spinner = Arc::new(Image::from_bytes(
        ImageFormat::Webp,
        NACHO_SPINNER_BYTES.to_vec(),
    ));
    (logo, spinner)
}

fn format_text_view_content(raw_text: &str, is_markdown: bool) -> std::borrow::Cow<'_, str> {
    if is_markdown {
        std::borrow::Cow::Borrowed(raw_text)
    } else {
        std::borrow::Cow::Owned(escape_plain_html(raw_text))
    }
}

fn take_char_prefix(text: &str, count: usize) -> String {
    match text.char_indices().nth(count) {
        Some((byte_idx, _)) => text[..byte_idx].to_owned(),
        None => text.to_owned(),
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
        let content = if let Some(root) = self.ui_root.clone() {
            render_ui_root(self, &root, palette, window, cx)
        } else {
            match &self.launch_mode {
                LaunchMode::InProcess { .. } => {
                    render_in_process_splash(self, palette, cx).into_any_element()
                }
                LaunchMode::Remote(endpoint) => {
                    render_fallback_connect(self, endpoint, palette, cx).into_any_element()
                }
            }
        };
        let mut root = div()
            .relative()
            .size_full()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_root_key_down))
            .child(content);
        if let Some(menu) = self.open_context_menu.clone() {
            root = root.child(crate::render_layout::render_context_menu_overlay(
                &menu, palette, cx,
            ));
        }
        if let Some(lb) = self.lightbox.clone() {
            root = root.child(media::render_lightbox_overlay(&lb, palette, cx));
        }
        root
    }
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
    let transport = Arc::new(UiTransport::Remote {
        client: Arc::new(NachoClient::new()),
        endpoint: endpoint.clone(),
    });
    let (ws_target_tx, ws_target_rx) = watch::channel(ws_target_for(endpoint));
    runtime.spawn(run_ws_listener(ws_target_rx, notify_tx.clone()));
    (Some(transport), Some(input), Some(ws_target_tx))
}

fn render_in_process_splash(
    app: &NachoApp,
    palette: NachoPalette,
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
            .child(div().text_xs().text_color(palette.failed_fg).child(err.clone()))
            .child(
                Button::new("in-process-retry")
                    .primary()
                    .with_size(Size::Small)
                    .label("Retry")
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
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let mut panel = v_flex()
        .w(px(420.))
        .p_6()
        .gap_4()
        .rounded(px(14.))
        .bg(palette.panel)
        .border_1()
        .border_color(palette.border)
        .child(render_fallback_header(app, palette))
        .child(
            div()
                .text_xs()
                .text_color(palette.muted)
                .child(format!("Endpoint ({})", endpoint.display_url())),
        );
    if let Some(input) = app.fallback_endpoint_input.as_ref() {
        panel = panel.child(render_fallback_form(app, input, cx));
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
    cx: &mut Context<NachoApp>,
) -> impl IntoElement {
    let is_connecting = matches!(app.connection, ConnectionStatus::Connecting);
    h_flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(input).with_size(Size::Small)),
        )
        .child(
            Button::new("fallback-connect")
                .primary()
                .with_size(Size::Small)
                .disabled(is_connecting)
                .label(if is_connecting {
                    "Connecting"
                } else {
                    "Connect"
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.connect_from_fallback(cx);
                })),
        )
}

fn ws_target_for(endpoint: &EndpointKind) -> Option<WsTarget> {
    match endpoint {
        EndpointKind::Local(_) => endpoint.ws_url().map(WsTarget::LocalWs),
        EndpointKind::RemoteHttp { .. } => Some(WsTarget::PollRemote),
    }
}

async fn run_ws_listener(
    mut target_rx: watch::Receiver<Option<WsTarget>>,
    notify_tx: mpsc::UnboundedSender<RefreshSignal>,
) {
    loop {
        let current = target_rx.borrow_and_update().clone();
        match current {
            None => {
                if target_rx.changed().await.is_err() {
                    break;
                }
            }
            Some(WsTarget::LocalWs(url)) => {
                if !listen_ws_until_change(&url, &mut target_rx, &notify_tx).await {
                    break;
                }
            }
            Some(WsTarget::PollRemote) => {
                if !poll_until_change(&mut target_rx, &notify_tx).await {
                    break;
                }
            }
        }
    }
}

async fn listen_ws_until_change(
    ws_url: &str,
    target_rx: &mut watch::Receiver<Option<WsTarget>>,
    notify_tx: &mpsc::UnboundedSender<RefreshSignal>,
) -> bool {
    let mut backoff_ms = 500_u64;
    loop {
        tokio::select! {
            changed = target_rx.changed() => return changed.is_ok(),
            conn = tokio_tungstenite::connect_async(ws_url) => {
                if let Ok((mut stream, _)) = conn {
                    backoff_ms = 500;
                    let _ = notify_tx.send(RefreshSignal::Event);
                    if !read_ws_frames(&mut stream, target_rx, notify_tx).await {
                        return false;
                    }
                    if target_rx.has_changed().unwrap_or(false) {
                        return true;
                    }
                }
            }
        }
        tokio::select! {
            changed = target_rx.changed() => return changed.is_ok(),
            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {
                backoff_ms = (backoff_ms * 2).min(5_000);
            }
        }
    }
}

async fn read_ws_frames<S>(
    stream: &mut S,
    target_rx: &mut watch::Receiver<Option<WsTarget>>,
    notify_tx: &mpsc::UnboundedSender<RefreshSignal>,
) -> bool
where
    S: futures_util::Stream<
            Item = Result<Message, tokio_tungstenite::tungstenite::Error>,
        > + Unpin,
{
    loop {
        tokio::select! {
            changed = target_rx.changed() => return changed.is_ok(),
            frame = stream.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => {
                        if is_session_update(text.as_str()) {
                            let _ = notify_tx.send(RefreshSignal::Event);
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return true,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}

async fn poll_until_change(
    target_rx: &mut watch::Receiver<Option<WsTarget>>,
    notify_tx: &mpsc::UnboundedSender<RefreshSignal>,
) -> bool {
    loop {
        tokio::select! {
            changed = target_rx.changed() => return changed.is_ok(),
            _ = tokio::time::sleep(Duration::from_secs(3)) => {
                let _ = notify_tx.send(RefreshSignal::Event);
            }
        }
    }
}

pub fn is_session_update(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("method").and_then(Value::as_str).map(str::to_owned))
        .as_deref()
        == Some("session/update")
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
