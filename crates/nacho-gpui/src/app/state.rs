use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, AppContext as _, ClipboardEntry, ClipboardItem, Context, Entity, Focusable as _,
    FollowMode, Image, PathPromptOptions, Pixels, Point, Window,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use gpui_component::text::TextViewState;
use nacho_contracts::file_store::{AttachmentRef, MAX_FILE_BYTES};
use nacho_contracts::llm::ImageAttachment;
use nacho_contracts::ui::{ComposerBinding, DropdownAction, DropdownItem, UiActionReq};
use serde_json::{Map, Value, json};

use crate::client::FileUpload;
use crate::lightbox::LightboxState;
use crate::media::{self, LightboxEntry, MAX_ATTACHMENTS_PER_MESSAGE, PendingFile, PendingImage};

use super::{
    CachedTextView, ComposerSpec, ContextMenuState, NachoApp, TextInputSpec,
    format_text_view_content,
};

#[derive(Clone, Default)]
pub struct DropdownOpenOpts {
    pub search: Option<String>,
    pub has_detail: bool,
    pub on_open_action: Option<DropdownAction>,
}

impl NachoApp {
    pub fn collect_field_values(&self, field_ids: &[String], cx: &App) -> Map<String, Value> {
        let mut fields = Map::new();
        for field_id in field_ids {
            if let Some(input) = self.text_inputs.get(field_id) {
                let val = input.read(cx).value().to_string();
                fields.insert(field_id.clone(), Value::String(val));
            } else if let Some(composer) = self
                .drafts
                .active
                .get(field_id)
                .and_then(|key| self.composers.get(key))
            {
                let val = composer.read(cx).value().to_string();
                fields.insert(field_id.clone(), Value::String(val));
            }
        }
        fields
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

    pub fn collect_composer_files(&self, field_ids: &[String]) -> Vec<AttachmentRef> {
        let mut out = Vec::new();
        for field_id in field_ids {
            if let Some(items) = self.composer_files.get(field_id) {
                out.extend(items.iter().filter_map(|item| item.attachment.clone()));
            }
        }
        out
    }

    pub fn composer_has_uploading_files(&self, field_ids: &[String]) -> bool {
        field_ids.iter().any(|field_id| {
            self.composer_files
                .get(field_id)
                .is_some_and(|items| items.iter().any(|item| item.uploading))
        })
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
        if let Some(scope_id) = self.composer_scopes.get(field_id).cloned() {
            return self.handle_scoped_paste(field_id, &scope_id, clipboard, cx);
        }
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

    fn handle_scoped_paste(
        &mut self,
        field_id: &str,
        scope_id: &str,
        clipboard: &ClipboardItem,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut consumed = false;
        for entry in clipboard.entries() {
            match entry {
                ClipboardEntry::Image(source) => {
                    if self.attach_scoped_clipboard_image(field_id, scope_id, source, cx) {
                        consumed = true;
                    }
                }
                ClipboardEntry::ExternalPaths(paths) => {
                    if self.attach_scoped_paths(field_id, scope_id, &paths.0, cx) > 0 {
                        consumed = true;
                    }
                }
                ClipboardEntry::String(_) => {}
            }
        }
        consumed
    }

    fn next_file_local_id(&mut self) -> String {
        let seq = self.next_attachment_id;
        self.next_attachment_id = self.next_attachment_id.wrapping_add(1);
        format!("file_{seq}")
    }

    pub fn attach_scoped_paths(
        &mut self,
        field_id: &str,
        scope_id: &str,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> usize {
        let Some(transport) = self.transport.clone() else {
            return 0;
        };
        let mut attached = 0;
        for path in paths {
            let current_len = self.composer_files.get(field_id).map_or(0, Vec::len);
            if current_len >= MAX_ATTACHMENTS_PER_MESSAGE {
                break;
            }
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_FILE_BYTES {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .map_or_else(|| "file".to_owned(), str::to_owned);
            let mime_type = media::mime_from_path(path).to_owned();
            let preview = media::preview_image_from_path(path);
            let local_id = self.next_file_local_id();
            self.push_pending_file(
                field_id,
                PendingFile {
                    local_id: local_id.clone(),
                    name: name.clone(),
                    mime_type: mime_type.clone(),
                    size_bytes: meta.len(),
                    uploading: true,
                    attachment: None,
                    preview,
                },
            );
            self.spawn_path_upload(
                transport.clone(),
                (field_id.to_owned(), local_id),
                (path.clone(), scope_id.to_owned(), name, mime_type),
                cx,
            );
            attached += 1;
        }
        if attached > 0 {
            cx.notify();
        }
        attached
    }

    fn attach_scoped_clipboard_image(
        &mut self,
        field_id: &str,
        scope_id: &str,
        source: &Image,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(transport) = self.transport.clone() else {
            return false;
        };
        let current_len = self.composer_files.get(field_id).map_or(0, Vec::len);
        if current_len >= MAX_ATTACHMENTS_PER_MESSAGE {
            return false;
        }
        let Some((name, mime, bytes)) = media::clipboard_image_parts(source) else {
            return false;
        };
        let local_id = self.next_file_local_id();
        self.push_pending_file(
            field_id,
            PendingFile {
                local_id: local_id.clone(),
                name: name.clone(),
                mime_type: mime.to_owned(),
                size_bytes: bytes.len() as u64,
                uploading: true,
                attachment: None,
                preview: Some(Arc::new(source.clone())),
            },
        );
        self.spawn_bytes_upload(
            transport,
            (field_id.to_owned(), local_id),
            (scope_id.to_owned(), name, mime.to_owned(), bytes),
            cx,
        );
        cx.notify();
        true
    }

    fn push_pending_file(&mut self, field_id: &str, entry: PendingFile) {
        self.composer_files
            .entry(field_id.to_owned())
            .or_default()
            .push(entry);
    }

    fn spawn_path_upload(
        &self,
        transport: Arc<crate::transport::UiTransport>,
        slot: (String, String),
        target: (PathBuf, String, String, String),
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        let (field_id, local_id) = slot;
        let (path, scope_id, name, mime_type) = target;
        let handle = runtime.spawn(async move {
            crate::transport::upload_file_path(&transport, &path, &scope_id, &name, &mime_type).await
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                this.finish_file_upload(&field_id, &local_id, result, cx);
            });
        })
        .detach();
    }

    fn spawn_bytes_upload(
        &self,
        transport: Arc<crate::transport::UiTransport>,
        slot: (String, String),
        target: (String, String, String, Vec<u8>),
        cx: &mut Context<Self>,
    ) {
        let runtime = self.runtime.clone();
        let (field_id, local_id) = slot;
        let (scope_id, name, mime_type, bytes) = target;
        let handle = runtime.spawn(async move {
            let file = FileUpload {
                scope_id: &scope_id,
                name: &name,
                mime_type: &mime_type,
                bytes,
            };
            crate::transport::upload_file_bytes(&transport, file).await
        });
        cx.spawn(async move |this, cx| {
            let result = handle.await.ok().and_then(Result::ok);
            let _ = this.update(cx, |this, cx| {
                this.finish_file_upload(&field_id, &local_id, result, cx);
            });
        })
        .detach();
    }

    fn finish_file_upload(
        &mut self,
        field_id: &str,
        local_id: &str,
        uploaded: Option<AttachmentRef>,
        cx: &mut Context<Self>,
    ) {
        if let Some(items) = self.composer_files.get_mut(field_id) {
            if let Some(att) = uploaded {
                if let Some(entry) = items.iter_mut().find(|item| item.local_id == local_id) {
                    entry.uploading = false;
                    entry.name = att.name.clone();
                    entry.mime_type = att.mime_type.clone();
                    entry.size_bytes = att.size_bytes;
                    entry.attachment = Some(att);
                }
            } else {
                items.retain(|item| item.local_id != local_id);
            }
        }
        cx.notify();
    }

    pub fn prompt_attach_files(
        &mut self,
        field_id: String,
        scope_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                let _ = this.update(cx, |this, cx| {
                    this.attach_scoped_paths(&field_id, &scope_id, &paths, cx);
                });
            }
        })
        .detach();
    }

    pub fn remove_composer_file(
        &mut self,
        field_id: &str,
        local_id: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(items) = self.composer_files.get_mut(field_id) {
            items.retain(|item| item.local_id != local_id);
        }
        cx.notify();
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
        self.dropdown = Default::default();
        self.open_context_menu = None;
        self.lightbox = Some(LightboxState::new(images, index));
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
        state.step(delta);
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
        if next || cx.reduce_motion() {
            self.collapsing_disclosures.remove(id);
        } else {
            self.collapsing_disclosures.insert(id.to_owned(), epoch);
            let target_id = id.to_owned();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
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

    pub fn toggle_dropdown(
        &mut self,
        id: String,
        opts: DropdownOpenOpts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dropdown.id.as_deref() == Some(id.as_str()) {
            self.close_dropdown(cx);
            return;
        }
        self.dropdown.exit = None;
        self.dropdown.closing = None;
        self.dropdown.opener = window.focused(cx);
        self.dropdown.id = Some(id);
        self.dropdown.cursor.reset();
        self.dropdown.focus = (opts.has_detail && opts.search.is_none()).then(|| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            focus
        });
        if let Some(placeholder) = opts.search {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            cx.subscribe_in(&state, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.dropdown.cursor.reset();
                    this.dropdown.cursor.preview = true;
                    cx.notify();
                }
            })
            .detach();
            state.update(cx, |input, cx| input.focus(window, cx));
            self.dropdown.search = Some(state);
        } else {
            self.dropdown.search = None;
        }
        if let Some(req) = crate::render_controls::dropdown_on_open_req(
            opts.on_open_action.as_ref(),
            &self.pending_actions,
        ) {
            self.dispatch_background_ui_action(req, cx);
        }
        cx.notify();
    }

    pub fn close_dropdown(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.dropdown.id.take() {
            self.dropdown.focus = None;
            if !cx.reduce_motion() {
                self.dropdown.closing = Some(id);
                self.dropdown.exit = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        this.dropdown = Default::default();
                        cx.notify();
                    });
                }));
            } else {
                self.dropdown.search = None;
            }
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
        self.dropdown = Default::default();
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
        self.dropdown
            .search
            .as_ref()
            .filter(|_| {
                self.dropdown
                    .id
                    .as_deref()
                    .or(self.dropdown.closing.as_deref())
                    == Some(id)
            })
            .cloned()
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
        self.dropdown.cursor.reset();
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
        if spec.submit_action.is_some() || spec.change_action.is_some() {
            let change = spec.change_action.filter(|_| !masked).map(str::to_owned);
            let field_id = spec.field_id.to_owned();
            let service = spec.service.to_owned();
            let plugin_id = spec.plugin_id.to_owned();
            let submit = spec.submit_action.map(str::to_owned);
            cx.subscribe_in(&state, window, move |this, entity, event, window, cx| {
                let action = match event {
                    InputEvent::PressEnter { .. } => submit.as_ref(),
                    InputEvent::Change => change.as_ref(),
                    _ => None,
                };
                if let Some(action) = action {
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
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        self.composer_bindings
            .insert(key.to_owned(), spec.submit_bindings.to_vec());
        self.composer_fields
            .insert(key.to_owned(), spec.field_id.to_owned());
        if let Some(existing) = self.composers.get(key) {
            return existing.clone();
        }
        self.drafts.detach_pending(key);
        let placeholder = spec.placeholder.to_owned();
        let state = cx.new(|cx| {
            TextareaState::new(window, cx)
                .submit_on_enter(true)
                .auto_grow(2, 6)
                .placeholder(placeholder)
        });
        let field_id = spec.field_id.to_owned();
        let service = spec.service.to_owned();
        let plugin_id = spec.plugin_id.to_owned();
        let action_id = spec.action_id.to_owned();
        let local = key.to_owned();
        self.composer_submits
            .insert((service.clone(), action_id.clone()));
        cx.subscribe_in(&state, window, move |this, entity, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.activity.reset();
                this.drafts.edited.insert(local.clone());
                cx.notify();
            }
            if matches!(event, InputEvent::PressEnter { shift: false, .. })
                && this.drafts.active.get(&field_id) == Some(&local)
            {
                let binding = this.composer_binding(&local, "Enter");
                let text = entity.read(cx).value().trim().to_owned();
                let ids = [local.clone()];
                let Some(payload) = this.build_composer_submit_payload(&ids, text) else {
                    return;
                };
                let req = match binding {
                    Some(binding) => UiActionReq {
                        surface_id: field_id.clone(),
                        plugin_id: binding.target.plugin_id.clone(),
                        service: binding.target.service.clone(),
                        action_id: binding.target.action_id.clone(),
                        payload: merge_composer_payload(binding.target.payload, payload),
                    },
                    None => UiActionReq {
                        surface_id: field_id.clone(),
                        plugin_id: plugin_id.clone(),
                        service: service.clone(),
                        action_id: action_id.clone(),
                        payload,
                    },
                };
                this.submit(req, &ids, window, cx);
            }
        })
        .detach();
        self.watch_composer_suggest(key, &state, window, cx);
        self.composers.insert(key.to_owned(), state.clone());
        state
    }

    fn composer_binding(&self, key: &str, chord: &str) -> Option<ComposerBinding> {
        self.composer_bindings
            .get(key)
            .and_then(|bindings| {
                bindings
                    .iter()
                    .find(|binding| binding.chord.eq_ignore_ascii_case(chord))
            })
            .cloned()
    }

    pub(super) fn dispatch_composer_binding(
        &mut self,
        chord: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(key) = self.composers.iter().find_map(|(key, editor)| {
            editor
                .read(cx)
                .focus_handle(cx)
                .is_focused(window)
                .then(|| key.clone())
        }) else {
            return false;
        };
        let Some(binding) = self.composer_binding(&key, chord) else {
            return false;
        };
        let text = self
            .composers
            .get(&key)
            .map(|editor| editor.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        let ids = [key.clone()];
        let Some(payload) = self.build_composer_submit_payload(&ids, text) else {
            return false;
        };
        let surface_id = self
            .composer_fields
            .get(&key)
            .cloned()
            .unwrap_or_else(|| key.clone());
        let req = UiActionReq {
            surface_id,
            plugin_id: binding.target.plugin_id.clone(),
            service: binding.target.service.clone(),
            action_id: binding.target.action_id.clone(),
            payload: merge_composer_payload(binding.target.payload, payload),
        };
        self.submit(req, &ids, window, cx);
        true
    }

    fn build_composer_submit_payload(
        &mut self,
        ids: &[String],
        text: String,
    ) -> Option<Value> {
        let scoped = ids
            .first()
            .is_some_and(|id| self.composer_scopes.contains_key(id));
        if scoped {
            if self.composer_has_uploading_files(ids) {
                return None;
            }
            let attachments = self.collect_composer_files(ids);
            if text.is_empty() && attachments.is_empty() {
                return None;
            }
            let mut payload = Map::new();
            payload.insert("text".to_owned(), Value::String(text));
            if !attachments.is_empty()
                && let Ok(val) = serde_json::to_value(&attachments)
            {
                payload.insert("attachments".to_owned(), val);
            }
            return Some(Value::Object(payload));
        }
        let images = self.collect_composer_images(ids);
        if text.is_empty() && images.is_empty() {
            return None;
        }
        let mut payload = Map::new();
        payload.insert("text".to_owned(), Value::String(text));
        if !images.is_empty()
            && let Ok(val) = serde_json::to_value(&images)
        {
            payload.insert("images".to_owned(), val);
        }
        Some(Value::Object(payload))
    }

}

fn merge_composer_payload(mut base: Value, built: Value) -> Value {
    if !base.is_object() {
        return built;
    }
    if let (Some(target), Some(fields)) = (base.as_object_mut(), built.as_object()) {
        for (key, value) in fields {
            target.insert(key.clone(), value.clone());
        }
    }
    base
}
