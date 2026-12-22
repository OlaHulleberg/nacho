mod downloads;

use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui::{Context, Entity, Focusable as _, KeyDownEvent, Window};
use gpui_component::input::{InputEvent, InputState};
use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiPatchOp, UiSnapshot, UiUpdateRes, apply_patch_op,
};
use nacho_host_local::client::{WatchEvent, WatchOptions};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

use crate::client::{ClientError, EndpointKind, NachoClient};
use crate::render_chat_list::{
    VirtualSyncOutcome, apply_patch_to_virtual_scrolls, sync_virtual_scrolls, take_virtual_scrolls,
};
use crate::render_content::build_markdown_style;
use crate::theme::{NachoPalette, apply_gpui_theme_with_patch};
use crate::transport::{LaunchMode, RefreshSignal, UiTransport, boot_in_process};

use super::refresh_gate::{RefreshDecision, RefreshGate};
use super::{ConnectionStatus, NachoApp, ToastItem, resolve_theme_mode};

const INITIAL_SNAPSHOT_RETRY_DELAYS_MS: [u64; 3] = [400, 800, 1600];
const EMPTY_ROOT_ERROR: &str =
    "No UI root is available. Retry or launch with --safe-mode to check disabled plugins.";

fn non_zero_version(version: u64) -> Option<u64> {
    (version > 0).then_some(version)
}

struct ActionCompletion {
    surface_id: String,
    seq: u64,
    result: Result<UiUpdateRes, ClientError>,
    toast: Option<(String, bool)>,
    drafts: Vec<super::drafts::Submission>,
    accepted: bool,
}

fn pin_key(req: &UiActionReq, target: bool) -> String {
    format!("dropdown-pin:{target}:{}:{}", req.service, req.surface_id)
}

fn pending_pin(actions: &HashSet<String>, req: &UiActionReq) -> Option<bool> {
    [true, false]
        .into_iter()
        .find(|&target| actions.contains(&pin_key(req, target)))
}

fn begin_pin(actions: &mut HashSet<String>, req: &UiActionReq, pinned: bool) -> Option<String> {
    if pending_pin(actions, req).is_some() {
        return None;
    }
    let key = pin_key(req, !pinned);
    actions.insert(key.clone());
    Some(key)
}

fn finish_background<T>(
    actions: &mut HashSet<String>,
    key: &str,
    outcome: Result<T, ClientError>,
) -> Option<T> {
    actions.remove(key);
    outcome.ok()
}

impl NachoApp {
    pub(super) fn begin_initial_sync(&mut self, launch_mode: LaunchMode, cx: &mut Context<Self>) {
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
                let snapshot = fetch_initial_snapshot_with_backoff(&transport).await;
                let recovery = crate::transport::recovery_notice(&transport).await;
                Ok((transport, snapshot, recovery))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((transport, snapshot_res, recovery)) => {
                        this.transport = Some(transport);
                        this.apply_snapshot_result(snapshot_res, cx);
                        if let Some(message) = recovery {
                            this.push_toast(message, true, cx);
                        }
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
            let _ = tx.send(endpoint);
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
        let is_initial = self.ui_root.is_none();

        if is_initial {
            self.connection = ConnectionStatus::Connecting;
            cx.notify();
        }

        cx.spawn(async move |this, cx| {
            let result = run_on_tokio(&runtime, async move {
                if is_initial {
                    fetch_initial_snapshot_with_backoff(&transport).await
                } else {
                    transport.get_ui_snapshot().await
                }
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

    pub fn push_toast(
        &mut self,
        message: impl Into<String>,
        is_danger: bool,
        cx: &mut Context<Self>,
    ) {
        let text = message.into();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let id = self.next_toast_id;
        self.next_toast_id = self.next_toast_id.saturating_add(1);
        if self.toasts.len() >= 3 {
            self.toasts.remove(0);
        }
        self.toasts.push(ToastItem {
            id,
            message: trimmed.to_owned(),
            is_danger,
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(3500))
                .await;
            let _ = this.update(cx, |this, cx| {
                let before = this.toasts.len();
                this.toasts.retain(|t| t.id != id);
                if this.toasts.len() != before {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn dispatch_ui_action(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        self.dispatch_with_drafts(req, Vec::new(), cx);
    }

    pub(super) fn dispatch_with_drafts(
        &mut self,
        req: UiActionReq,
        drafts: Vec<super::drafts::Submission>,
        cx: &mut Context<Self>,
    ) {
        let handled = self.try_handle_client_action(&req, cx);
        let Some(transport) = self.transport.clone().filter(|_| !handled) else {
            self.finish_submissions(drafts, false);
            return;
        };
        let surface_id = req.surface_id.clone();
        let track_pending = drafts.is_empty();
        self.begin_dispatched_action(&req, track_pending, cx);
        let runtime = Arc::clone(&self.runtime);
        let snapshot_gen = Arc::clone(&self.snapshot_gen);
        let synced_version = Arc::clone(&self.synced_version);
        let notify_tx = self.notify_tx.clone();
        let notify_tx_err = self.notify_tx.clone();
        let _ = notify_tx.send(RefreshSignal::ActionStarted(Instant::now()));
        cx.spawn(async move |this, cx| {
            let gen_for_err = Arc::clone(&snapshot_gen);
            let outcome = run_on_tokio(&runtime, async move {
                let res = transport.dispatch_ui_action(&req).await;
                let toast = extract_action_toast(&res);
                let accepted = res.as_ref().is_ok_and(|out| out.ok);
                let snapshot_started = Instant::now();
                let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let since = non_zero_version(synced_version.load(Ordering::SeqCst));
                let update = match res {
                    Ok(_) => fetch_ui_update(&transport, since).await,
                    Err(err) => Err(err),
                };
                let _ = notify_tx.send(RefreshSignal::ActionFinished { snapshot_started });
                Ok((seq, update, toast, accepted))
            })
            .await;
            let (seq, result, toast, accepted) = match outcome {
                Ok(quad) => quad,
                Err(err) => {
                    let _ = notify_tx_err.send(RefreshSignal::ActionFinished {
                        snapshot_started: Instant::now(),
                    });
                    (
                        gen_for_err.fetch_add(1, Ordering::SeqCst) + 1,
                        Err(err),
                        None,
                        false,
                    )
                }
            };
            let _ = this.update(cx, |this, cx| {
                this.finish_dispatched_action(
                    ActionCompletion {
                        surface_id,
                        seq,
                        result,
                        toast,
                        drafts,
                        accepted,
                    },
                    cx,
                );
            });
        })
        .detach();
    }

    fn begin_dispatched_action(
        &mut self,
        req: &UiActionReq,
        track_pending: bool,
        cx: &mut Context<Self>,
    ) {
        self.begin_preview(req);
        self.exits
            .begin_for_action(self.ui_root.as_deref(), req, Instant::now());
        if track_pending {
            self.mark_action_pending(&req.surface_id, cx);
        }
    }

    fn finish_dispatched_action(&mut self, done: ActionCompletion, cx: &mut Context<Self>) {
        self.voice.action_finished(&done.surface_id, done.accepted);
        self.pending_actions.remove(&done.surface_id);
        self.pending_since.remove(&done.surface_id);
        self.live_pending_actions.remove(&done.surface_id);
        self.pending_toggles.remove(&done.surface_id);
        self.pending_widths.remove(&done.surface_id);
        if let Some((msg, is_danger)) = done.toast {
            self.push_toast(msg, is_danger, cx);
        }
        if matches!(done.result, Ok(UiUpdateRes::Patch { .. })) {
            self.finish_preview(&done.surface_id);
        }
        let _ = self.apply_update_if_newer(done.seq, done.result, cx);
        self.exits.finish_action(
            &done.surface_id,
            done.accepted,
            self.ui_root.as_deref(),
            Instant::now(),
        );
        self.finish_submissions(done.drafts, done.accepted);
        self.finish_preview(&done.surface_id);
        cx.notify();
    }

    pub fn dropdown_pin_state(&self, req: &UiActionReq, pinned: bool) -> bool {
        pending_pin(&self.pending_actions, req).unwrap_or(pinned)
    }

    pub fn dispatch_pin_action(&mut self, req: UiActionReq, pinned: bool, cx: &mut Context<Self>) {
        let Some(transport) = self.transport.clone() else {
            return;
        };
        if let Some(key) = begin_pin(&mut self.pending_actions, &req, pinned) {
            cx.notify();
            self.dispatch_background(transport, req, key, cx);
        }
    }

    pub fn dispatch_background_ui_action(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        let Some(transport) = self.transport.clone() else {
            return;
        };
        let key = req.surface_id.clone();
        if !key.is_empty() {
            self.pending_actions.insert(key.clone());
        }
        self.dispatch_background(transport, req, key, cx);
    }

    fn dispatch_background(
        &mut self,
        transport: Arc<UiTransport>,
        req: UiActionReq,
        key: String,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let snapshot_gen = Arc::clone(&self.snapshot_gen);
        let synced_version = Arc::clone(&self.synced_version);
        cx.spawn(async move |this, cx| {
            let outcome = run_on_tokio(&runtime, async move {
                let res = transport.dispatch_ui_action(&req).await;
                let toast = extract_action_toast(&res);
                if !res.as_ref().is_ok_and(|out| {
                    out.ok && out.data.get("changed").and_then(Value::as_bool) != Some(false)
                }) {
                    return Ok((None, toast));
                }
                let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let since = non_zero_version(synced_version.load(Ordering::SeqCst));
                let update = fetch_ui_update(&transport, since).await;
                Ok((Some((seq, update)), toast))
            })
            .await;
            let _ = this.update(cx, |this, cx| {
                if let Some((maybe_update, toast)) =
                    finish_background(&mut this.pending_actions, &key, outcome)
                {
                    if let Some((msg, is_danger)) = toast {
                        this.push_toast(msg, is_danger, cx);
                    }
                    if let Some((seq, result)) = maybe_update {
                        let _ = this.apply_update_if_newer(seq, result, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn shows_pending_spinner(&self, surface_id: &str, now: Instant) -> bool {
        self.pending_actions.contains(surface_id)
            && pending_spinner_elapsed(self.pending_since.get(surface_id).copied(), now)
    }

    fn mark_action_pending(&mut self, surface_id: &str, cx: &mut Context<Self>) {
        if surface_id.is_empty() {
            return;
        }
        self.pending_actions.insert(surface_id.to_owned());
        self.pending_since
            .entry(surface_id.to_owned())
            .or_insert_with(Instant::now);
        self.live_pending_actions.insert(surface_id.to_owned());
        let key = surface_id.to_owned();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.pending_actions.contains(&key) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn copy_text(&mut self, text: &str, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_owned()));
        let confirmed = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref()
            == Some(text);
        if confirmed {
            self.push_toast("Copied to clipboard", false, cx);
        } else {
            self.push_toast(
                "Couldn’t confirm copy. Select the text and copy manually.",
                true,
                cx,
            );
        }
    }

    fn download_file(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        let Some(name) = nacho_host_local::client::suggested_download_name(&req) else {
            self.push_toast("Invalid download name", true, cx);
            return;
        };
        let Some(transport) = self.transport.clone() else {
            self.push_toast("Not connected", true, cx);
            return;
        };
        let home = std::env::home_dir().unwrap_or_default();
        let downloads = home.join("Downloads");
        let directory = if downloads.is_dir() { downloads } else { home };
        let picker = cx.prompt_for_new_path(&directory, Some(name));
        let runtime = Arc::clone(&self.runtime);
        cx.spawn(async move |this, cx| {
            let path = match picker.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => return,
                _ => {
                    let _ = this.update(cx, |app, cx| app.push_toast("Couldn't open Save As", true, cx));
                    return;
                }
            };
            let key = req.surface_id.clone();
            let _ = this.update(cx, |app, cx| app.mark_action_pending(&key, cx));
            let result = run_on_tokio(&runtime, async move {
                transport.save_download(&req, &path).await
            }).await;
            let _ = this.update(cx, |app, cx| {
                app.pending_actions.remove(&key);
                app.pending_since.remove(&key);
                app.live_pending_actions.remove(&key);
                match result {
                    Ok(()) => app.push_toast("File saved", false, cx),
                    Err(err) => app.push_toast(err.to_string(), true, cx),
                }
            });
        }).detach();
    }

    fn try_handle_client_action(&mut self, req: &UiActionReq, cx: &mut Context<Self>) -> bool {
        if req.action_id == "open_download" {
            self.open_download(req.clone(), cx);
            return true;
        }
        if req.action_id == "download_file" {
            self.download_file(req.clone(), cx);
            return true;
        }
        if req.service == "client.clipboard" {
            if let Some(text) = req.payload.get("text").and_then(Value::as_str) {
                self.copy_text(text, cx);
            }
            return true;
        }
        if self
            .composer_submits
            .iter()
            .any(|(service, action_id)| *service == req.service && *action_id == req.action_id)
        {
            self.arm_chat_follow();
        }
        false
    }


    pub(super) fn spawn_refresh_loop(
        &self,
        mut notify_rx: mpsc::UnboundedReceiver<RefreshSignal>,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let snapshot_gen = Arc::clone(&self.snapshot_gen);
        cx.spawn(async move |this, cx| {
            let min_gap = Duration::from_millis(12);
            let mut last_fetch: Option<Instant> = None;
            let mut gate = RefreshGate::default();
            while let Some(first) = notify_rx.recv().await {
                if let Some(prev) = last_fetch {
                    let elapsed = prev.elapsed();
                    if elapsed < min_gap {
                        cx.background_executor().timer(min_gap - elapsed).await;
                    }
                }
                let ready = wait_until_fetch_ready(
                    &mut gate,
                    &mut notify_rx,
                    first,
                    cx.background_executor(),
                )
                .await;
                let Some(true) = ready else {
                    if ready.is_none() {
                        break;
                    }
                    continue;
                };
                let Ok((transport, since)) = this.read_with(cx, |this, _| {
                    (this.transport.clone(), this.sync_since_version())
                }) else {
                    break;
                };
                let Some(transport) = transport else {
                    continue;
                };
                last_fetch = Some(Instant::now());
                gate.covered_until = last_fetch;
                let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let result =
                    run_on_tokio(&runtime, async move { fetch_ui_update(&transport, since).await })
                        .await;
                if this
                    .update(cx, |this, cx| {
                        if this.apply_update_if_newer(seq, result, cx) {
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

    fn sync_since_version(&self) -> Option<u64> {
        (self.ui.version > 0 && self.ui_root.is_some()).then_some(self.ui.version)
    }

    fn record_ui_version(&mut self, version: u64) {
        self.ui.version = version;
        if self.ui_root.is_some() {
            self.synced_version.store(version, Ordering::SeqCst);
        }
    }

    fn clear_live_pending_actions(&mut self) {
        for id in self.live_pending_actions.drain() {
            self.pending_actions.remove(&id);
            self.pending_since.remove(&id);
        }
    }

    fn apply_update_if_newer(
        &mut self,
        seq: u64,
        result: Result<UiUpdateRes, ClientError>,
        cx: &mut Context<Self>,
    ) -> bool {
        if seq < self.applied_gen {
            return false;
        }
        self.applied_gen = seq;
        match result {
            Ok(UiUpdateRes::Unchanged { version }) => {
                self.record_ui_version(version);
                false
            }
            Ok(UiUpdateRes::Patch { patch }) => {
                if self.preview.is_none()
                    && patch.base_version == self.ui.version
                    && self.apply_ui_patch_ops(&patch.ops)
                {
                    self.record_ui_version(patch.version);
                    self.clear_live_pending_actions();
                    return true;
                }
                self.refresh_snapshot(cx);
                false
            }
            Ok(UiUpdateRes::Snapshot { snapshot }) => self.apply_snapshot_result(Ok(*snapshot), cx),
            Err(err) => self.apply_snapshot_result(Err(err), cx),
        }
    }

    fn apply_ui_patch_ops(&mut self, ops: &[UiPatchOp]) -> bool {
        for op in ops {
            if apply_patch_to_virtual_scrolls(&mut self.virtual_scrolls, op) {
                continue;
            }
            let applied_root = self
                .ui_root
                .as_mut()
                .is_some_and(|root| apply_patch_op(Arc::make_mut(root), op));
            if !applied_root {
                return false;
            }
        }
        true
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
                if next_root.is_none() && self.ui_root.is_some() {
                    self.push_toast(
                        "UI refresh failed. Keeping the last working view.",
                        true,
                        cx,
                    );
                    return true;
                }
                if next_root.is_none() {
                    return self.set_connection_error(EMPTY_ROOT_ERROR.to_owned());
                }
                let next_scrolls = next_root
                    .as_mut()
                    .map(take_virtual_scrolls)
                    .unwrap_or_default();
                if next_root.as_ref().is_some_and(|next| !self.supersedes_preview(next)) {
                    return false;
                }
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
                    self.record_ui_version(snapshot.version);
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
                self.synced_version.store(self.ui.version, Ordering::SeqCst);
                self.clear_live_pending_actions();
                true
            }
            Err(err) => self.set_connection_error(err.to_string()),
        }
    }

    fn set_connection_error(&mut self, message: String) -> bool {
        let next = ConnectionStatus::Error(message);
        if self.connection == next {
            return false;
        }
        self.connection = next;
        true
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

    pub(super) fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if self.lightbox.is_some() {
            return;
        }
        if key.eq_ignore_ascii_case("escape") {
            if self.voice.cancel_native() {
                cx.notify();
                return;
            }
            if self.open_context_menu.is_some() {
                self.close_context_menu(cx);
                return;
            }
            if self.dropdown.id.is_some() {
                self.close_dropdown(cx);
                return;
            }
            if let Some(req) = self.layers.dismissal()
                && !self.pending_actions.contains(&req.surface_id)
            {
                self.dispatch_ui_action(req, cx);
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

pub(super) async fn run_ws_listener(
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

pub fn is_session_update(raw: &str) -> bool {
    serde_json::from_str::<Value>(raw).is_ok_and(|v| v["method"] == "session/update")
}

fn extract_action_toast(res: &Result<UiActionRes, ClientError>) -> Option<(String, bool)> {
    match res {
        Ok(action_res) => action_res
            .message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| (m.to_owned(), !action_res.ok)),
        Err(err) => Some((err.to_string(), true)),
    }
}

async fn fetch_initial_snapshot_with_backoff(
    transport: &UiTransport,
) -> Result<UiSnapshot, ClientError> {
    fetch_initial_snapshot_with_delays(transport, &INITIAL_SNAPSHOT_RETRY_DELAYS_MS).await
}

async fn fetch_initial_snapshot_with_delays(
    transport: &UiTransport,
    delays_ms: &[u64],
) -> Result<UiSnapshot, ClientError> {
    let mut attempt = 0;
    loop {
        let last_err = match transport.get_ui_snapshot().await {
            Ok(snapshot) if snapshot.root.is_some() => return Ok(snapshot),
            Ok(_) => ClientError::Kernel(EMPTY_ROOT_ERROR.to_owned()),
            Err(err) => err,
        };
        let Some(&delay_ms) = delays_ms.get(attempt) else {
            return Err(last_err);
        };
        attempt += 1;
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
}

fn drain_signals(rx: &mut mpsc::UnboundedReceiver<RefreshSignal>, out: &mut Vec<RefreshSignal>) {
    while let Ok(sig) = rx.try_recv() {
        out.push(sig);
    }
}

async fn wait_until_fetch_ready(
    gate: &mut RefreshGate,
    notify_rx: &mut mpsc::UnboundedReceiver<RefreshSignal>,
    first: RefreshSignal,
    executor: &gpui::BackgroundExecutor,
) -> Option<bool> {
    let mut signals = vec![first];
    drain_signals(notify_rx, &mut signals);
    let mut decision = gate.decide(&signals, Instant::now());
    while let RefreshDecision::Defer(wait) = decision {
        let next = {
            let recv = std::pin::pin!(notify_rx.recv());
            let timer = std::pin::pin!(executor.timer(wait));
            match futures_util::future::select(recv, timer).await {
                futures_util::future::Either::Left((Some(sig), _)) => Some(Some(sig)),
                futures_util::future::Either::Left((None, _)) => None,
                futures_util::future::Either::Right((_, _)) => Some(None),
            }
        };
        signals.clear();
        match next {
            None => return None,
            Some(Some(sig)) => {
                signals.push(sig);
                drain_signals(notify_rx, &mut signals);
            }
            Some(None) => {}
        }
        decision = gate.decide(&signals, Instant::now());
    }
    Some(decision == RefreshDecision::Fetch)
}

async fn fetch_ui_update(
    transport: &UiTransport,
    since: Option<u64>,
) -> Result<UiUpdateRes, ClientError> {
    if let Some(version) = since.filter(|&v| v > 0) {
        match transport.get_ui_update(Some(version)).await {
            Err(ClientError::Kernel(msg))
                if msg.contains("unknown_method") || msg.contains("unsupported") => {}
            other => return other,
        }
    }
    Ok(UiUpdateRes::Snapshot {
        snapshot: Box::new(transport.get_ui_snapshot().await?),
    })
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

fn pending_spinner_elapsed(since: Option<Instant>, now: Instant) -> bool {
    since.is_some_and(|started| now.duration_since(started) >= Duration::from_millis(400))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nacho_contracts::services;
    use nacho_kernel::{BoxFuture, Context as KernelContext, KernelError, Manifest, Payload, PluginInstance};

    #[test]
    fn action_toasts_respect_silent_rejections_and_explicit_messages() {
        let toast = |ok, message: Option<&str>| {
            extract_action_toast(&Ok(UiActionRes {
                ok,
                message: message.map(str::to_owned),
                data: Value::Null,
            }))
        };
        assert_eq!(toast(false, None), None);
        assert_eq!(toast(false, Some("  ")), None);
        assert_eq!(toast(false, Some(" Failed ")), Some(("Failed".into(), true)));
        assert_eq!(toast(true, Some("Saved")), Some(("Saved".into(), false)));
    }

    #[test]
    fn optimistic_pin_survives_intermediate_updates_and_rolls_back_on_failure() {
        let req = UiActionReq {
            surface_id: "pin-row".into(),
            service: "test".into(),
            plugin_id: "test".into(),
            action_id: "arbitrary".into(),
            payload: Value::Null,
        };
        let mut actions = HashSet::new();
        let shown = |actions: &HashSet<String>, pinned| pending_pin(actions, &req).unwrap_or(pinned);
        assert!(!shown(&actions, false));
        let key = begin_pin(&mut actions, &req, false).unwrap();
        assert!(shown(&actions, false));
        assert!(shown(&actions, true));
        assert!(begin_pin(&mut actions, &req, true).is_none());
        let confirmed = finish_background(&mut actions, &key, Ok(true)).unwrap();
        assert!(shown(&actions, confirmed));
        assert!(!shown(&actions, false));
        let key = begin_pin(&mut actions, &req, true).unwrap();
        assert!(!shown(&actions, true));
        let failure = Err::<bool, _>(ClientError::Network("offline".into()));
        assert!(finish_background(&mut actions, &key, failure).is_none());
        assert!(shown(&actions, confirmed));
    }

    struct EmptyUiService;

    impl PluginInstance for EmptyUiService {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.empty-ui".to_owned(),
                version: "0.1.0".to_owned(),
                provides: vec![services::UI.to_owned()],
                requires: Vec::new(),
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: KernelContext,
            _config: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::UI)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _service: &'a str,
            _method: &'a str,
            _input: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            Box::pin(async move { Payload::json(&UiSnapshot::default()) })
        }
    }

    #[tokio::test]
    async fn initial_snapshot_fails_instead_of_hanging_when_ui_root_is_empty() {
        let kernel = nacho_kernel::Kernel::new();
        kernel
            .register_plugin(Arc::new(EmptyUiService), Payload::empty())
            .await
            .unwrap();
        let transport = UiTransport::InProcess { kernel };
        let res = fetch_initial_snapshot_with_delays(&transport, &[1, 1]).await;
        match res {
            Err(ClientError::Kernel(msg)) => assert_eq!(msg, EMPTY_ROOT_ERROR),
            other => panic!("expected empty root error, got {other:?}"),
        }
    }

    struct RecordingUiService {
        methods: std::sync::Mutex<Vec<String>>,
    }

    impl PluginInstance for RecordingUiService {
        fn describe(&self) -> Manifest {
            Manifest {
                id: "test.recording-ui".to_owned(),
                version: "0.1.0".to_owned(),
                provides: vec![services::UI.to_owned()],
                requires: Vec::new(),
            }
        }

        fn mount<'a>(
            &'a self,
            ctx: KernelContext,
            _config: Payload,
        ) -> BoxFuture<'a, Result<(), KernelError>> {
            Box::pin(async move {
                ctx.provide_service(services::UI)?;
                Ok(())
            })
        }

        fn invoke_service<'a>(
            &'a self,
            _service: &'a str,
            method: &'a str,
            input: Payload,
        ) -> BoxFuture<'a, Result<Payload, KernelError>> {
            let method = method.to_owned();
            self.methods
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(method.clone());
            Box::pin(async move {
                match method.as_str() {
                    "get_update" => {
                        let req: nacho_contracts::ui::UiUpdateReq = input.parse_json()?;
                        let version = req.since_version.unwrap_or(0);
                        Payload::json(&UiUpdateRes::Unchanged { version })
                    }
                    "get_snapshot" => Payload::json(&UiSnapshot {
                        version: 7,
                        ..UiSnapshot::default()
                    }),
                    other => Err(KernelError::plugin("unknown_method", other)),
                }
            })
        }
    }

    #[tokio::test]
    async fn fetch_ui_update_uses_incremental_update_when_since_is_nonzero() {
        let plugin = Arc::new(RecordingUiService {
            methods: std::sync::Mutex::new(Vec::new()),
        });
        let kernel = nacho_kernel::Kernel::new();
        kernel
            .register_plugin(Arc::clone(&plugin) as Arc<dyn PluginInstance>, Payload::empty())
            .await
            .unwrap();
        let transport = UiTransport::InProcess { kernel };

        let snap = fetch_ui_update(&transport, None).await.unwrap();
        assert!(matches!(snap, UiUpdateRes::Snapshot { snapshot } if snapshot.version == 7));
        let zero = fetch_ui_update(&transport, Some(0)).await.unwrap();
        assert!(matches!(zero, UiUpdateRes::Snapshot { snapshot } if snapshot.version == 7));
        let inc = fetch_ui_update(&transport, Some(7)).await.unwrap();
        assert_eq!(inc, UiUpdateRes::Unchanged { version: 7 });
        assert_eq!(
            *plugin.methods.lock().unwrap(),
            vec!["get_snapshot", "get_snapshot", "get_update"]
        );
    }

    #[test]
    fn delayed_pending_spinner_waits_for_400ms_threshold() {
        let start = Instant::now();
        assert!(!pending_spinner_elapsed(None, start));
        assert!(!pending_spinner_elapsed(Some(start), start));
        assert!(!pending_spinner_elapsed(
            Some(start),
            start + Duration::from_millis(399)
        ));
        assert!(pending_spinner_elapsed(
            Some(start),
            start + Duration::from_millis(400)
        ));
    }
}
