mod backend_downloads;
#[cfg(feature = "desktop")]
mod downloads;

use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gpui::{Context, Focusable as _, KeyDownEvent, Window};
use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiPatchOp, UiSnapshot, UiUpdateRes, apply_patch_op,
};
use serde_json::Value;
use tokio::sync::mpsc;

use super::RefreshSignal;
use crate::backend::{RefreshError, UiClient};
use crate::render_chat_list::{
    VirtualSyncOutcome, apply_patch_to_virtual_scrolls, sync_virtual_scrolls, take_virtual_scrolls,
};
use crate::render_content::build_markdown_style;
use crate::theme::{NachoPalette, apply_gpui_theme_with_patch};

use super::refresh_gate::{RefreshDecision, RefreshGate};
use super::{ConnectionStatus, NachoApp, ToastItem, resolve_theme_mode};

const INITIAL_SNAPSHOT_RETRY_DELAYS_MS: [u64; 3] = [400, 800, 1600];
const EMPTY_ROOT_ERROR: &str =
    "No UI root is available. Retry or launch with --safe-mode to check disabled plugins.";

fn non_zero_version(version: u64) -> Option<u64> {
    (version > 0).then_some(version)
}

struct DispatchedOutcome {
    seq: u64,
    result: Option<Result<UiUpdateRes, String>>,
    toast: Option<(String, bool)>,
    restore: Option<super::drafts::ComposerDraftRestore>,
    accepted: bool,
    draft_consumed: bool,
    snapshot_started: Instant,
}

impl DispatchedOutcome {
    fn failed(seq: u64, err: String) -> Self {
        Self {
            seq,
            result: Some(Err(err)),
            toast: None,
            restore: None,
            accepted: false,
            draft_consumed: false,
            snapshot_started: Instant::now(),
        }
    }

    fn into_completion(
        self,
        token: u64,
        action_id: String,
        surface_id: String,
        drafts: Vec<super::drafts::Submission>,
    ) -> ActionCompletion {
        ActionCompletion {
            token,
            action_id,
            surface_id,
            seq: self.seq,
            result: self.result,
            toast: self.toast,
            restore: self.restore,
            drafts,
            accepted: self.accepted,
            draft_consumed: self.draft_consumed,
        }
    }
}

async fn run_dispatched_action(
    transport: UiClient,
    req: UiActionReq,
    snapshot_gen: Arc<std::sync::atomic::AtomicU64>,
    synced_version: Arc<std::sync::atomic::AtomicU64>,
) -> Result<DispatchedOutcome, String> {
    let res = transport.dispatch_ui_action(req).await;
    let toast = extract_action_toast(&res);
    let accepted = res.as_ref().is_ok_and(|out| out.ok);
    let draft_consumed = res
        .as_ref()
        .is_ok_and(|out| out.ok || out.data["prompt_recorded"].as_bool() == Some(true));
    let snapshot_started = Instant::now();
    let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
    let since = non_zero_version(synced_version.load(Ordering::SeqCst));
    let restore = extract_composer_draft(&res);
    let result = match res {
        Ok(_) if accepted => Some(transport.get_ui_update(since).await),
        Ok(_) => None,
        Err(err) => Some(Err(err)),
    };
    Ok(DispatchedOutcome {
        seq,
        result,
        toast,
        restore,
        accepted,
        draft_consumed,
        snapshot_started,
    })
}

struct ActionCompletion {
    token: u64,
    action_id: String,
    surface_id: String,
    seq: u64,
    result: Option<Result<UiUpdateRes, String>>,
    toast: Option<(String, bool)>,
    restore: Option<super::drafts::ComposerDraftRestore>,
    drafts: Vec<super::drafts::Submission>,
    accepted: bool,
    draft_consumed: bool,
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
    outcome: Result<T, String>,
) -> Option<T> {
    actions.remove(key);
    outcome.ok()
}

impl NachoApp {
    pub(super) fn invalidate_snapshot(&mut self) {
        if self.injected_backend().is_some() {
            self.refresh.interrupt.send_replace(());
        }
        self.refresh.applied_gen = self.refresh.snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.refresh.synced_version.store(0, Ordering::SeqCst);
        self.request_update();
    }

    pub fn refresh_snapshot(&mut self, cx: &mut Context<Self>) {
        if self.injected_backend().is_some() {
            if matches!(self.connection, ConnectionStatus::Error(_)) {
                self.connection = ConnectionStatus::Connecting;
                cx.notify();
            }
            self.invalidate_snapshot();
            return;
        }
        let Some(transport) = self.backend() else {
            #[cfg(feature = "desktop")]
            self.retry_boot(cx);
            return;
        };
        let runtime = Arc::clone(&self.runtime);
        let seq = self.refresh.snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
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

    pub fn dispatch_ui_action(&mut self, mut req: UiActionReq, cx: &mut Context<Self>) {
        if req.service == nacho_contracts::ui::LOCAL_FORM {
            cx.notify();
            match self.drafts.forms.handle(&req) {
                Ok(Some(submission)) => req = submission,
                Ok(None) => return,
                Err(message) => return self.push_toast(message, true, cx),
            }
        }
        self.dispatch_with_drafts(req, Vec::new(), cx);
    }

    pub(super) fn dispatch_with_drafts(
        &mut self,
        req: UiActionReq,
        drafts: Vec<super::drafts::Submission>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(feature = "desktop")]
        self.ephemeral.clear(cx);
        let handled = self.try_handle_client_action(&req, cx);
        let Some(transport) = self.backend().filter(|_| !handled) else {
            self.finish_submissions(&req.surface_id, drafts, false);
            return;
        };
        let surface_id = req.surface_id.clone();
        let action_id = req.action_id.clone();
        let token = self.begin_dispatched_action(&req, drafts.is_empty(), cx);
        let runtime = Arc::clone(&self.runtime);
        let snapshot_gen = Arc::clone(&self.refresh.snapshot_gen);
        let synced_version = Arc::clone(&self.refresh.synced_version);
        let notify_tx = self.refresh.notify_tx.clone();
        let _ = notify_tx.send(RefreshSignal::ActionStarted(Instant::now()));
        cx.spawn(async move |this, cx| {
            let gen_for_err = Arc::clone(&snapshot_gen);
            let outcome = run_on_tokio(
                &runtime,
                run_dispatched_action(transport, req, snapshot_gen, synced_version),
            )
            .await
            .unwrap_or_else(|err| {
                let seq = gen_for_err.fetch_add(1, Ordering::SeqCst) + 1;
                DispatchedOutcome::failed(seq, err)
            });
            let _ = notify_tx.send(RefreshSignal::ActionFinished {
                snapshot_started: outcome.snapshot_started,
            });
            let _ = this.update(cx, |this, cx| {
                this.finish_dispatched_action(
                    outcome.into_completion(token, action_id, surface_id, drafts),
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
    ) -> u64 {
        let token = self.begin_preview(req);
        if !self
            .exits
            .begin_for_action(self.ui_root.as_deref(), req, Instant::now())
        {
            self.previews.track_wait(token);
        }
        if track_pending {
            self.mark_action_pending(&req.surface_id, cx);
        }
        cx.notify();
        token
    }

    fn clear_action_pending(&mut self, id: &str) {
        self.pending_actions.remove(id);
        self.pending_since.remove(id);
        self.live_pending_actions.remove(id);
        self.pending_widths.remove(id);
    }

    fn finish_dispatched_action(&mut self, done: ActionCompletion, cx: &mut Context<Self>) {
        #[cfg(feature = "desktop")]
        self.voice.action_finished(&done.surface_id, done.accepted);
        self.clear_action_pending(&done.surface_id);
        if let Some((msg, is_danger)) = done.toast {
            self.push_toast(msg, is_danger, cx);
        }
        let submitted = self.previews.finish(done.token);
        if submitted && !done.accepted && self.frame_action.is_none() {
            self.frame_action = Some(done.action_id);
        }
        if let Some(draft) = done.restore {
            self.drafts.queue_restore(draft);
        }
        if let Some(result) = done.result {
            self.apply_update_if_newer(done.seq, result, cx);
        } else {
            self.request_update();
        }
        self.exits.finish_action(
            &done.surface_id,
            done.accepted,
            self.ui_root.as_deref(),
            Instant::now(),
        );
        self.finish_submissions(&done.surface_id, done.drafts, done.draft_consumed);
        cx.notify();
    }

    pub fn dropdown_pin_state(&self, req: &UiActionReq, pinned: bool) -> bool {
        pending_pin(&self.pending_actions, req).unwrap_or(pinned)
    }

    pub fn dispatch_pin_action(&mut self, req: UiActionReq, pinned: bool, cx: &mut Context<Self>) {
        let Some(transport) = self.backend() else {
            return;
        };
        if let Some(key) = begin_pin(&mut self.pending_actions, &req, pinned) {
            cx.notify();
            self.dispatch_background(transport, req, key, cx);
        }
    }

    pub fn dispatch_background_ui_action(&mut self, req: UiActionReq, cx: &mut Context<Self>) {
        let Some(transport) = self.backend() else {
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
        transport: UiClient,
        req: UiActionReq,
        key: String,
        cx: &mut Context<Self>,
    ) {
        let runtime = Arc::clone(&self.runtime);
        let snapshot_gen = Arc::clone(&self.refresh.snapshot_gen);
        let synced_version = Arc::clone(&self.refresh.synced_version);
        cx.spawn(async move |this, cx| {
            let outcome = run_on_tokio(&runtime, async move {
                let res = transport.dispatch_ui_action(req).await;
                let toast = extract_action_toast(&res);
                if !res.as_ref().is_ok_and(|out| {
                    out.ok && out.data.get("changed").and_then(Value::as_bool) != Some(false)
                }) {
                    return Ok((None, toast));
                }
                let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
                let since = non_zero_version(synced_version.load(Ordering::SeqCst));
                let update = transport.get_ui_update(since).await;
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

    fn try_handle_client_action(&mut self, req: &UiActionReq, cx: &mut Context<Self>) -> bool {
        if self.pane_state.handle_action(req) {
            self.keyboard(false);
            cx.notify();
            return true;
        }
        if matches!(req.action_id.as_str(), "open_download" | "download_file") {
            #[cfg(feature = "desktop")]
            if self.transport().is_some() {
                if req.action_id == "open_download" {
                    self.open_download(req.clone(), cx);
                } else {
                    self.download_file(req.clone(), cx);
                }
                return true;
            }
            if let Some(client) = self.download_client() {
                self.start_backend_download(client, req.clone(), cx);
                return true;
            }
            self.push_toast("File downloads are unavailable on this device.", true, cx);
            return true;
        }
        if req.service == "client.clipboard" {
            if let Some(text) = req.payload.get("text").and_then(Value::as_str) {
                self.copy_text(text, cx);
            }
            return true;
        }
        if self
            .drafts
            .submits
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
        let snapshot_gen = Arc::clone(&self.refresh.snapshot_gen);
        let mut interrupt = self.refresh.interrupt.subscribe();
        let task = cx.spawn(async move |this, cx| {
            let mut gate = RefreshGate::default();
            let mut polling = None;
            let executor = cx.background_executor().clone();
            while let Some(first) = next_refresh(&mut notify_rx, polling, &executor).await {
                match wait_until_fetch_ready(&mut gate, &mut notify_rx, first, &executor).await {
                    None => break,
                    Some(false) => continue,
                    Some(true) => {}
                }
                let Ok(target) = this.read_with(cx, |app, _| app.refresh_target()) else {
                    break;
                };
                let Some((transport, since)) = target else {
                    polling = None;
                    continue;
                };
                gate.covered_until = Some(Instant::now());
                let seq = snapshot_gen.fetch_add(1, Ordering::SeqCst) + 1;
                if interrupt.borrow_and_update().has_changed() {
                    polling = None;
                }
                let read =
                    run_on_tokio(&runtime, async move { Ok(transport.poll_ui(since).await) });
                let result = tokio::select! {
                    biased;
                    _ = interrupt.changed() => {
                        polling = None;
                        continue;
                    }
                    outcome = read => outcome.unwrap_or_else(|error| Err(error.into())),
                };
                let Ok(next) = this.update(cx, |app, cx| app.finish_poll(seq, result, polling, cx))
                else {
                    break;
                };
                polling = next;
            }
        });
        cx.on_release(move |_, _| drop(task)).detach();
    }

    fn finish_poll(
        &mut self,
        seq: u64,
        result: Result<UiUpdateRes, RefreshError>,
        previous: Option<Duration>,
        cx: &mut Context<Self>,
    ) -> Option<Duration> {
        let active = self.refresh.window_active && self.injected_backend().is_some();
        if seq < self.refresh.applied_gen {
            return (active && self.ui_root.is_some())
                .then(|| poll_interval(&self.connection, previous, false));
        }
        let retry = result
            .as_ref()
            .err()
            .map_or(Some(Duration::ZERO), |error| error.retry_after);
        if active
            && self.ui_root.is_none()
            && previous.is_none()
            && result.is_err()
            && let Some(delay) = retry.filter(|delay| *delay <= Duration::from_secs(2))
        {
            self.refresh.applied_gen = seq;
            cx.notify();
            return Some(delay.max(Duration::from_millis(400)));
        }
        let previous = previous.filter(|_| self.connection != ConnectionStatus::Connected);
        let changed = self.apply_update_if_newer(seq, result.map_err(|e| e.message), cx);
        if changed {
            cx.notify();
        }
        if !active || self.ui_root.is_none() {
            return None;
        }
        let minimum = retry.filter(|delay| *delay <= Duration::from_secs(300))?;
        let busy = changed || !self.pending_actions.is_empty();
        Some(poll_interval(&self.connection, previous, busy).max(minimum))
    }

    fn refresh_target(&self) -> Option<(UiClient, Option<u64>)> {
        if !self.refresh.window_active && self.injected_backend().is_some() {
            return None;
        }
        let since = non_zero_version(self.refresh.synced_version.load(Ordering::SeqCst));
        Some((self.backend()?, since))
    }

    fn record_ui_version(&mut self, version: u64) {
        self.ui.version = version;
        if self.ui_root.is_some() {
            self.refresh.synced_version.store(version, Ordering::SeqCst);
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
        result: Result<UiUpdateRes, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if seq < self.refresh.applied_gen {
            return false;
        }
        self.refresh.applied_gen = seq;
        match result {
            Ok(UiUpdateRes::Unchanged { version }) => {
                if self.injected_backend().is_some() && version != self.ui.version {
                    self.refresh_snapshot(cx);
                    return false;
                }
                self.record_ui_version(version);
                let recovered = self.connection != ConnectionStatus::Connected;
                self.connection = ConnectionStatus::Connected;
                recovered
            }
            Ok(UiUpdateRes::Patch { patch }) => {
                if patch.base_version == self.ui.version
                    && patch.version >= patch.base_version
                    && self.apply_ui_patch_ops(&patch.ops)
                {
                    self.connection = ConnectionStatus::Connected;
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
        result: Result<UiSnapshot, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if seq < self.refresh.applied_gen {
            return false;
        }
        self.refresh.applied_gen = seq;
        self.apply_snapshot_result(result, cx)
    }

    pub(super) fn apply_snapshot_result(
        &mut self,
        result: Result<UiSnapshot, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        match result {
            Ok(mut snapshot) => {
                let Some(mut next_root) = snapshot.root.take() else {
                    if self.injected_backend().is_some() {
                        return self.set_connection_error("No UI is available.".to_owned());
                    }
                    if self.ui_root.is_some() {
                        self.push_toast(
                            "UI refresh failed. Keeping the last working view.",
                            true,
                            cx,
                        );
                        return true;
                    }
                    return self.set_connection_error(EMPTY_ROOT_ERROR.to_owned());
                };
                let next_scrolls = take_virtual_scrolls(&mut next_root);
                let theme_changed = self.ui_root.is_none() || self.ui.theme != snapshot.theme;
                let root_changed = self.ui_root.as_deref() != Some(&next_root);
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
                    self.previews.clear_submission();
                    self.ui_root = Some(Arc::new(next_root));
                }
                self.refresh
                    .synced_version
                    .store(self.ui.version, Ordering::SeqCst);
                self.clear_live_pending_actions();
                true
            }
            Err(err) => self.set_connection_error(err),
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

    pub(crate) fn any_text_input_focused(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.dropdown
            .search
            .as_ref()
            .is_some_and(|state| state.read(cx).focus_handle(cx).is_focused(window))
            || self.drafts.text_areas.values().any(|(_, state)| state.read(cx).focus_handle(cx).is_focused(window))
            || self
                .text_inputs
                .values()
                .any(|state| state.read(cx).focus_handle(cx).is_focused(window))
            || self
                .composers
                .values()
                .any(|state| state.read(cx).focus_handle(cx).is_focused(window))
    }

    pub fn handle_system_back(
        &mut self,
        keyboard_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.prevent_default();
        if self.navigate_back(keyboard_visible, window, cx) {
            cx.stop_propagation();
        }
    }

    pub fn navigate_back(
        &mut self,
        keyboard_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.navigate_back_inner(
            keyboard_visible || self.any_text_input_focused(window, cx),
            window,
            cx,
        )
    }

    pub(super) fn navigate_back_inner(
        &mut self,
        dismiss_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.menus.hold.dismiss(cx) {
            return true;
        }
        if dismiss_input {
            self.focus_handle.focus(window, cx);
            self.keyboard(false);
            return true;
        }
        if let Some(state) = &mut self.lightbox {
            if state.dismiss_menu() {
                cx.notify();
                return true;
            }
            self.close_lightbox(cx);
            return true;
        }
        self.dismiss(cx)
            || self.layers.dismissal().is_some()
            || (!self.pane_state.overlay_visible && self.navigate_panes(false, window, cx))
    }

    pub(super) fn navigate_forward(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        !self.navigation_blocked() && self.navigate_panes(true, window, cx)
    }

    pub(super) fn navigation_blocked(&self) -> bool {
        self.menus.hold.active()
            || self.lightbox.is_some()
            || self.menus.context.is_some()
            || self.dropdown.id.is_some()
            || self.suggest_visible()
            || self.pane_state.overlay_visible
            || self.layers.dismissal().is_some()
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        #[cfg(feature = "desktop")]
        if self.ephemeral.clear(cx) || self.voice.cancel_native() {
            cx.notify();
            return true;
        }
        if self.menus.context.is_some() {
            self.close_context_menu(cx);
        } else if self.dropdown.id.is_some() {
            self.close_dropdown(cx);
        } else if self.dismiss_open_suggest(cx) {
            return true;
        } else if let Some(req) = self.layers.dismissal()
            && !self.pending_actions.contains(&req.surface_id)
        {
            self.dispatch_ui_action(req, cx);
        } else {
            return false;
        }
        true
    }

    pub(super) fn on_root_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lightbox.is_some() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let escape = key.eq_ignore_ascii_case("escape");
        if escape && self.menus.hold.dismiss(cx) {
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if escape && window.default_prevented() && self.injected_backend().is_some() {
            return;
        }
        if !escape || !(self.dismiss(cx) || self.return_to_primary_pane(window, cx)) {
            let mods = event.keystroke.modifiers;
            let focused = self.any_text_input_focused(window, cx);
            let Some(binding) =
                crate::keybindings::match_keybinding(&self.ui.keybindings, key, mods, focused)
            else {
                return;
            };
            let req = UiActionReq {
                surface_id: binding.id.clone(),
                plugin_id: binding.plugin_id.clone(),
                service: binding.service.clone(),
                action_id: binding.action_id.clone(),
                payload: binding.payload.clone(),
            };
            self.dispatch_ui_action(req, cx);
        }
        if escape && self.injected_backend().is_some() {
            window.prevent_default();
            cx.stop_propagation();
        }
    }
}

fn poll_interval(status: &ConnectionStatus, previous: Option<Duration>, busy: bool) -> Duration {
    if matches!(status, ConnectionStatus::Error(_)) {
        let last = previous.unwrap_or(Duration::from_millis(500));
        return (last * 2).min(Duration::from_secs(16));
    }
    Duration::from_secs(if busy { 1 } else { 3 })
}

async fn next_refresh(
    rx: &mut mpsc::UnboundedReceiver<RefreshSignal>,
    interval: Option<Duration>,
    executor: &gpui::BackgroundExecutor,
) -> Option<RefreshSignal> {
    let Some(delay) = interval else {
        return rx.recv().await;
    };
    tokio::select! {
        signal = rx.recv() => signal,
        _ = executor.timer(delay) => Some(RefreshSignal::Event(Instant::now())),
    }
}

fn extract_composer_draft(
    res: &Result<UiActionRes, String>,
) -> Option<super::drafts::ComposerDraftRestore> {
    let out = res.as_ref().ok().filter(|out| out.ok)?;
    serde::Deserialize::deserialize(out.data.get("composer_draft")?).ok()
}

fn extract_action_toast(res: &Result<UiActionRes, String>) -> Option<(String, bool)> {
    match res {
        Ok(action_res) => action_res
            .message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| (m.to_owned(), !action_res.ok)),
        Err(err) => Some((err.clone(), true)),
    }
}

pub(super) async fn fetch_initial_snapshot_with_backoff(
    transport: &UiClient,
) -> Result<UiSnapshot, String> {
    fetch_initial_snapshot_with_delays(transport, &INITIAL_SNAPSHOT_RETRY_DELAYS_MS).await
}

async fn fetch_initial_snapshot_with_delays(
    transport: &UiClient,
    delays_ms: &[u64],
) -> Result<UiSnapshot, String> {
    let mut attempt = 0;
    loop {
        let last_err = match transport.get_ui_snapshot().await {
            Ok(snapshot) if snapshot.root.is_some() => return Ok(snapshot),
            Ok(_) => EMPTY_ROOT_ERROR.to_owned(),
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
    if let Some(last) = gate.covered_until {
        let min_gap = Duration::from_millis(12);
        if let Some(wait) = min_gap.checked_sub(last.elapsed()) {
            executor.timer(wait).await;
        }
    }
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

pub(super) async fn run_on_tokio<T: Send + 'static>(
    runtime: &tokio::runtime::Runtime,
    fut: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Result<T, String> {
    let (mut tx, rx) = tokio::sync::oneshot::channel();
    runtime.spawn(async move {
        tokio::select! {
            _ = tx.closed() => {}
            result = fut => { let _ = tx.send(result); }
        }
    });
    rx.await.map_err(|_| "background task dropped".to_owned())?
}

fn pending_spinner_elapsed(since: Option<Instant>, now: Instant) -> bool {
    since.is_some_and(|started| now.duration_since(started) >= Duration::from_millis(400))
}
