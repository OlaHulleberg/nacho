use std::collections::{BTreeMap, BTreeSet};

use nacho_contracts::ui::{
    UiClientContext, UiNode, UiPatchEvent, UiRenderReq, UiSlotUpdatedEvent, UiSurface,
    apply_patch_ops,
};
use serde_json::Value;

use crate::extensions::{CachedSlotMeta, ListExtensionsRes, SlotProvider};
use crate::sync::SyncOp;

pub(crate) const CACHE_TTL_MS: u64 = 60_000;

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn now_epoch_ms() -> u64 {
    0
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn now_epoch_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn is_fresh(at_ms: u64) -> bool {
    now_epoch_ms().saturating_sub(at_ms) < CACHE_TTL_MS
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ShellDirty {
    Clean,
    Scoped {
        slots: BTreeSet<String>,
        plugins: BTreeSet<String>,
    },
    Full,
}

struct CachedMetaEntry {
    meta: CachedSlotMeta,
    loaded_at_ms: u64,
}

struct CachedExtensionsEntry {
    extensions: ListExtensionsRes,
    bytes: Option<std::sync::Arc<[u8]>>,
    loaded_at_ms: u64,
}

#[derive(Clone, Copy)]
pub(crate) struct RenderKey<'a> {
    pub(crate) version: u64,
    pub(crate) client_context: Option<&'a UiClientContext>,
}

struct CachedRender<T> {
    client_context: Option<UiClientContext>,
    value: T,
}

impl<T> CachedRender<T> {
    fn new(key: RenderKey<'_>, value: T) -> Self {
        Self {
            client_context: key.client_context.cloned(),
            value,
        }
    }

    fn get(&self, key: RenderKey<'_>) -> Option<&T> {
        (self.client_context.as_ref() == key.client_context).then_some(&self.value)
    }
}

pub(crate) struct SlotCache {
    version: u64,
    meta_version: u64,
    slots: BTreeMap<String, CachedRender<Vec<UiNode>>>,
    last_good: BTreeMap<String, CachedRender<(SlotProvider, UiSurface)>>,
    meta: Option<CachedMetaEntry>,
    extensions: Option<CachedExtensionsEntry>,
    dirty: ShellDirty,
}

impl SlotCache {
    pub(crate) fn new() -> Self {
        Self {
            version: 1,
            meta_version: 1,
            slots: BTreeMap::new(),
            last_good: BTreeMap::new(),
            meta: None,
            extensions: None,
            dirty: ShellDirty::Full,
        }
    }

    pub(crate) fn render_key<'a>(
        &self,
        client_context: Option<&'a UiClientContext>,
    ) -> RenderKey<'a> {
        RenderKey {
            version: self.version,
            client_context,
        }
    }

    pub(crate) fn meta_version(&self) -> u64 {
        self.meta_version
    }

    pub(crate) fn mark_all_dirty(&mut self) {
        self.version += 1;
        self.meta_version += 1;
        self.last_good.clear();
        self.slots.clear();
        self.meta = None;
        self.extensions = None;
        self.dirty = ShellDirty::Full;
    }

    pub(crate) fn mark_all_slots_dirty(&mut self) {
        self.version += 1;
        self.slots.clear();
        self.dirty = ShellDirty::Full;
    }

    pub(crate) fn cached_meta(&self) -> Option<CachedSlotMeta> {
        self.meta
            .as_ref()
            .filter(|entry| is_fresh(entry.loaded_at_ms))
            .map(|entry| entry.meta.clone())
    }

    #[cfg_attr(feature = "native", allow(dead_code))]
    pub(crate) fn cached_extensions(&self) -> Option<ListExtensionsRes> {
        self.extensions
            .as_ref()
            .filter(|entry| is_fresh(entry.loaded_at_ms))
            .map(|entry| entry.extensions.clone())
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn cached_extensions_bytes(&mut self) -> Option<Vec<u8>> {
        let entry = self.extensions.as_mut()?;
        if !is_fresh(entry.loaded_at_ms) {
            return None;
        }
        if let Some(bytes) = &entry.bytes {
            return Some(bytes.to_vec());
        }
        let serialized = serde_json::to_vec(&entry.extensions).ok()?;
        entry.bytes = Some(std::sync::Arc::from(serialized.as_slice()));
        Some(serialized)
    }

    #[cfg_attr(feature = "native", allow(dead_code))]
    pub(crate) fn store_extensions(&mut self, meta_version: u64, extensions: ListExtensionsRes) {
        if self.meta_version != meta_version {
            return;
        }
        self.extensions = Some(CachedExtensionsEntry {
            extensions,
            bytes: None,
            loaded_at_ms: now_epoch_ms(),
        });
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn store_extensions_bytes(
        &mut self,
        meta_version: u64,
        extensions: ListExtensionsRes,
        bytes: std::sync::Arc<[u8]>,
    ) {
        if self.meta_version != meta_version {
            return;
        }
        self.extensions = Some(CachedExtensionsEntry {
            extensions,
            bytes: Some(bytes),
            loaded_at_ms: now_epoch_ms(),
        });
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
    pub(crate) fn store_meta_only(&mut self, meta_version: u64, meta: CachedSlotMeta) {
        if self.meta_version != meta_version {
            return;
        }
        self.meta = Some(CachedMetaEntry {
            meta,
            loaded_at_ms: now_epoch_ms(),
        });
    }

    pub(crate) fn apply_sync_op(&mut self, op: &SyncOp) -> Vec<String> {
        match op {
            SyncOp::Patch(event) => {
                self.on_patch_event(event.clone());
                Vec::new()
            }
            SyncOp::Slot(event) => {
                self.on_slot_updated(event.clone());
                Vec::new()
            }
            SyncOp::Stream => self.on_stream_event(),
            SyncOp::CenterStage => {
                self.mark_slot_names(&["center_stage"]);
                Vec::new()
            }
            SyncOp::UiUpdated(value) => self.on_ui_updated(value.as_ref()),
            SyncOp::AllSlots => {
                self.mark_all_slots_dirty();
                Vec::new()
            }
            SyncOp::All => {
                self.mark_all_dirty();
                Vec::new()
            }
        }
    }

    pub(crate) fn on_ui_updated(&mut self, value: Option<&Value>) -> Vec<String> {
        let Some(val) = value else {
            self.mark_all_dirty();
            return Vec::new();
        };
        let kind = string_field(val, "kind");
        if kind.as_deref() == Some("channels") {
            self.mark_slot_names(&["channels_stage", "sidebar_top", "left_rail"]);
            return Vec::new();
        }
        if matches!(kind.as_deref(), Some("stream" | "exec_stream")) {
            return self.on_stream_event();
        }
        if is_structural_kind(kind.as_deref()) {
            self.mark_all_dirty();
            return Vec::new();
        }
        let slot_id = string_field(val, "slot_id").or_else(|| string_field(val, "slot"));
        let surface_id = string_field(val, "surface_id");
        let plugin_id = string_field(val, "plugin_id");
        let session_id = string_field(val, "session_id");
        if slot_id.is_some() || surface_id.is_some() {
            self.on_slot_updated(UiSlotUpdatedEvent {
                plugin_id,
                surface_id,
                slot_id,
                session_id,
                kind,
            });
            return Vec::new();
        }
        self.route_domain_ui_updated(
            kind.as_deref(),
            plugin_id.as_deref(),
            string_field(val, "action_id").as_deref(),
            session_id.is_some(),
        );
        Vec::new()
    }

    fn route_domain_ui_updated(
        &mut self,
        kind: Option<&str>,
        plugin_id: Option<&str>,
        action_id: Option<&str>,
        has_session: bool,
    ) {
        match kind {
            Some("ui_compute") => self.dirty_compute_slots(plugin_id),
            Some("runtime_cache") => {
                self.mark_slot_names(&["right_drawer"]);
            }
            Some("plugin_repos" | "session_title") => {
                self.mark_slot_names(&["left_rail", "center_stage"]);
            }
            Some("stream_event" | "status") => {
                self.mark_slot_names(&["center_stage", "left_rail", "right_drawer"]);
            }
            Some(
                "providers" | "runtimes" | "sandboxes" | "acp_remote" | "accounts" | "voice"
                | "thread_titles" | "permissions" | "sync_pull",
            ) => self.dirty_domain_settings_slots(),
            Some("action") => self.route_action_ui_updated(plugin_id, action_id),
            Some("state") => self.mark_all_slots_dirty(),
            Some(_) => self.mark_all_slots_dirty(),
            None if has_session => {
                self.mark_slot_names(&["center_stage", "left_rail", "right_drawer"]);
            }
            None if plugin_id.is_some() => self.mark_all_slots_dirty(),
            None => self.mark_all_dirty(),
        }
    }

    fn route_action_ui_updated(&mut self, plugin_id: Option<&str>, action_id: Option<&str>) {
        match plugin_id {
            Some("nacho.ui-compute") => self.dirty_compute_slots(plugin_id),
            Some("nacho.ui.conversation") if is_center_only_action(action_id) => {
                if action_id == Some("open_file") {
                    self.mark_slot_names(&["center_stage", "right_drawer"]);
                } else {
                    self.mark_slot_names(&["center_stage"]);
                }
            }
            Some("nacho.ui.sidebar") if is_sidebar_only_action(action_id) => {
                self.mark_slot_names(&["left_rail"]);
            }
            _ => self.mark_all_slots_dirty(),
        }
    }

    fn dirty_compute_slots(&mut self, plugin_id: Option<&str>) {
        let mut slots = BTreeSet::from(["center_stage".to_owned()]);
        let mut plugins = BTreeSet::new();
        if let Some(pid) = plugin_id {
            self.collect_plugin_slots(pid, &mut slots);
            plugins.insert(pid.to_owned());
        }
        self.collect_settings_slots(&mut slots);
        slots.insert("startup".to_owned());
        self.mark_scoped_dirty(slots, plugins);
    }

    fn dirty_domain_settings_slots(&mut self) {
        let mut slots = BTreeSet::from([
            "center_stage".to_owned(),
            "left_rail".to_owned(),
            "right_drawer".to_owned(),
        ]);
        self.collect_settings_slots(&mut slots);
        slots.insert("startup".to_owned());
        self.mark_scoped_dirty(slots, BTreeSet::new());
    }

    fn mark_slot_names(&mut self, names: &[&str]) {
        let slots: BTreeSet<String> = names.iter().map(|s| (*s).to_owned()).collect();
        self.mark_scoped_dirty(slots, BTreeSet::new());
    }

    fn collect_plugin_slots(&self, plugin_id: &str, target: &mut BTreeSet<String>) {
        let Some(entry) = &self.meta else {
            return;
        };
        for provider in &entry.meta.providers {
            if provider.plugin_id == plugin_id {
                target.insert(provider.slot.clone());
            }
        }
        for surface in &entry.meta.surfaces {
            if surface.plugin_id == plugin_id {
                target.insert(surface.slot.clone());
            }
        }
    }

    fn collect_settings_slots(&self, target: &mut BTreeSet<String>) {
        let Some(entry) = &self.meta else {
            return;
        };
        for provider in &entry.meta.providers {
            if provider.slot.starts_with("settings:") {
                target.insert(provider.slot.clone());
            }
        }
    }

    pub(crate) fn on_slot_updated(&mut self, event: UiSlotUpdatedEvent) {
        let mut target_slots = BTreeSet::new();
        if let Some(slot) = event.slot_id {
            expand_parent_slot(&slot, &mut target_slots);
            target_slots.insert(slot);
        }
        let mut target_plugins = BTreeSet::new();
        if let Some(plugin_id) = event.plugin_id {
            self.collect_plugin_slots(&plugin_id, &mut target_slots);
            let parents: Vec<String> = target_slots.iter().cloned().collect();
            for slot in &parents {
                expand_parent_slot(slot, &mut target_slots);
            }
            target_plugins.insert(plugin_id);
        }
        if target_slots.is_empty() && target_plugins.is_empty() {
            self.mark_all_slots_dirty();
            return;
        }
        self.mark_scoped_dirty(target_slots, target_plugins);
    }

    pub(crate) fn on_patch_event(&mut self, event: UiPatchEvent) {
        if event.ops.is_empty() {
            return;
        }
        if let Some(slot_id) = &event.slot_id
            && let Some(nodes) = self.slots.get_mut(slot_id)
            && apply_to_slice(&mut nodes.value, &event.ops)
        {
            return;
        }
        for nodes in self.slots.values_mut() {
            if apply_to_slice(&mut nodes.value, &event.ops) {
                return;
            }
        }
        if event.slot_id.is_some() || event.plugin_id.is_some() {
            self.on_slot_updated(UiSlotUpdatedEvent {
                plugin_id: event.plugin_id,
                surface_id: None,
                slot_id: event.slot_id,
                session_id: None,
                kind: Some("patch_fallback".to_owned()),
            });
        }
    }

    pub(crate) fn on_stream_event(&mut self) -> Vec<String> {
        let Some(entry) = &self.meta else {
            self.mark_all_slots_dirty();
            return Vec::new();
        };
        let legacy: BTreeSet<String> = entry
            .meta
            .providers
            .iter()
            .filter(|provider| !provider.scoped_invalidation)
            .map(|provider| provider.slot.clone())
            .collect();
        if legacy.is_empty() {
            return Vec::new();
        }
        let list: Vec<String> = legacy.iter().cloned().collect();
        self.mark_scoped_dirty(legacy, BTreeSet::new());
        list
    }

    pub(crate) fn apply_render_req(&mut self, req: &UiRenderReq) {
        if req.dirty_slots.is_empty() && req.dirty_plugins.is_empty() {
            if matches!(self.dirty, ShellDirty::Clean) {
                self.mark_all_slots_dirty();
            }
            return;
        }
        let mut slots = BTreeSet::new();
        for slot in &req.dirty_slots {
            expand_parent_slot(slot, &mut slots);
            slots.insert(slot.clone());
        }
        let plugins: BTreeSet<String> = req.dirty_plugins.iter().cloned().collect();
        self.mark_scoped_dirty(slots, plugins);
    }

    fn mark_scoped_dirty(
        &mut self,
        target_slots: BTreeSet<String>,
        target_plugins: BTreeSet<String>,
    ) {
        self.version += 1;
        for slot in &target_slots {
            self.slots.remove(slot);
        }
        match &mut self.dirty {
            ShellDirty::Full => {}
            ShellDirty::Scoped { slots, plugins } => {
                slots.extend(target_slots);
                plugins.extend(target_plugins);
            }
            ShellDirty::Clean => {
                self.dirty = ShellDirty::Scoped {
                    slots: target_slots,
                    plugins: target_plugins,
                };
            }
        }
    }

    pub(crate) fn slot_if_clean(&self, key: RenderKey<'_>, slot: &str) -> Option<Vec<UiNode>> {
        if key.version != self.version || matches!(self.dirty, ShellDirty::Full) {
            return None;
        }
        if let ShellDirty::Scoped { slots, plugins } = &self.dirty {
            if slots.contains(slot) {
                return None;
            }
            if !plugins.is_empty() && self.slot_matches_plugins(slot, plugins) {
                return None;
            }
        }
        self.slots.get(slot)?.get(key).cloned()
    }

    fn slot_matches_plugins(&self, slot: &str, plugins: &BTreeSet<String>) -> bool {
        let Some(entry) = &self.meta else {
            return true;
        };
        entry
            .meta
            .providers
            .iter()
            .any(|p| p.slot == slot && plugins.contains(&p.plugin_id))
            || entry
                .meta
                .surfaces
                .iter()
                .any(|s| s.slot == slot && plugins.contains(&s.plugin_id))
    }

    pub(crate) fn resolve_provider(
        &mut self,
        key: RenderKey<'_>,
        provider: &SlotProvider,
        rendered: Result<Option<UiSurface>, ()>,
    ) -> Option<UiSurface> {
        match rendered {
            Ok(surface) => {
                if self.version == key.version {
                    if let Some(value) = &surface {
                        let entry = CachedRender::new(key, (provider.clone(), value.clone()));
                        self.last_good.insert(provider.id.clone(), entry);
                    } else {
                        self.last_good.remove(&provider.id);
                    }
                }
                surface
            }
            Err(()) => self.last_good
                .get(&provider.id)
                .and_then(|entry| entry.get(key))
                .filter(|(source, _)| source == provider)
                .map(|(_, surface)| surface.clone()),
        }
    }

    pub(crate) fn store_slot(&mut self, key: RenderKey<'_>, slot: &str, nodes: Vec<UiNode>) {
        if self.version != key.version {
            return;
        }
        self.slots
            .insert(slot.to_owned(), CachedRender::new(key, nodes));
        if let ShellDirty::Scoped { slots, .. } = &mut self.dirty {
            slots.remove(slot);
        }
    }

    pub(crate) fn finish_render(&mut self, version: u64, meta: CachedSlotMeta) {
        if self.version != version {
            return;
        }
        self.meta = Some(CachedMetaEntry {
            meta,
            loaded_at_ms: now_epoch_ms(),
        });
        self.dirty = ShellDirty::Clean;
    }
}

fn expand_parent_slot(slot: &str, target: &mut BTreeSet<String>) {
    if slot.starts_with("sidebar_") {
        target.insert("left_rail".to_owned());
    } else if slot.starts_with("settings:")
        || matches!(slot, "right_drawer" | "header_extra" | "composer_top")
    {
        target.insert("center_stage".to_owned());
    }
}

fn is_structural_kind(kind: Option<&str>) -> bool {
    matches!(
        kind,
        Some(
            "surface"
                | "provider"
                | "theme"
                | "layout"
                | "keybindings"
                | "unregister"
                | "plugins"
                | "extensions"
        )
    )
}

fn is_center_only_action(action_id: Option<&str>) -> bool {
    matches!(
        action_id,
        Some(
            "toggle_pin_model"
                | "refresh_models"
                | "sync_stale_models"
                | "set_model"
                | "set_reasoning"
                | "set_permission_mode"
                | "set_artwork"
                | "set_default_runtime"
                | "open_file"
                | "stop_turn"
                | "set_permission_grant"
                | "clear_remembered_approvals"
                | "reset_overrides"
                | "load_older_history"
                | "retry_history"
        )
    )
}

fn is_sidebar_only_action(action_id: Option<&str>) -> bool {
    matches!(
        action_id,
        Some(
            "toggle_archived"
                | "set_search"
                | "clear_search"
                | "search_next"
                | "search_previous"
                | "search_page"
                | "rename_thread"
                | "open_search"
                | "close_modal"
        )
    )
}

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn apply_to_slice(nodes: &mut [UiNode], ops: &[nacho_contracts::ui::UiPatchOp]) -> bool {
    for node in nodes.iter_mut().rev() {
        if apply_patch_ops(node, ops) {
            return true;
        }
    }
    false
}
