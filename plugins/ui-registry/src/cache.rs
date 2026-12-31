#[cfg(target_os = "wasi")]
mod versions;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use nacho_contracts::ui::{
    UiClientContext, UiPatch, UiPatchEvent, UiPatchOp, UiRenderReq, UiSlotUpdatedEvent, UiSnapshot,
    UiSurface, UiUpdateRes, apply_patch_ops, coalesce_patch_ops,
};
use serde_json::Value;

use crate::snapshot::RegistryMeta;
use crate::sync::SyncOp;

pub(crate) const SNAPSHOT_CACHE_TTL_MS: u64 = 60_000;
const MAX_PATCH_LOG: usize = 64;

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
    now_epoch_ms().saturating_sub(at_ms) < SNAPSHOT_CACHE_TTL_MS
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DirtyState {
    Clean,
    Scoped {
        providers: BTreeSet<String>,
        slots: BTreeSet<String>,
        plugins: BTreeSet<String>,
    },
    Full {
        refresh_meta: bool,
    },
}

struct CachedMeta {
    meta: RegistryMeta,
    loaded_at_ms: u64,
}

struct CachedSnapshot {
    version: u64,
    include_surfaces: bool,
    built_at_ms: u64,
    data: Arc<UiSnapshot>,
    bytes: Option<Arc<[u8]>>,
}

pub(crate) struct BuildPlan {
    pub(crate) version: u64,
    pub(crate) cached_meta: Option<RegistryMeta>,
    pub(crate) cached_providers: BTreeMap<String, UiSurface>,
    pub(crate) dirty_providers: Option<BTreeSet<String>>,
    pub(crate) render_req: UiRenderReq,
}

pub(crate) struct CompletedBuild {
    pub(crate) version: u64,
    pub(crate) meta: RegistryMeta,
    pub(crate) rendered_providers: BTreeMap<String, UiSurface>,
    pub(crate) snapshot: Arc<UiSnapshot>,
    pub(crate) bytes: Option<Arc<[u8]>>,
    pub(crate) include_surfaces: bool,
}

pub(crate) struct RegistryCache {
    version: u64,
    #[cfg(target_os = "wasi")]
    version_block_end: u64,
    client_context: Option<UiClientContext>,
    meta: Option<CachedMeta>,
    rendered_providers: BTreeMap<String, UiSurface>,
    dirty: DirtyState,
    snapshot: Option<CachedSnapshot>,
    patch_log: VecDeque<UiPatch>,
}

impl RegistryCache {
    pub(crate) fn new() -> Self {
        Self {
            version: 1,
            #[cfg(target_os = "wasi")]
            version_block_end: 0,
            client_context: None,
            meta: None,
            rendered_providers: BTreeMap::new(),
            dirty: DirtyState::Full { refresh_meta: true },
            snapshot: None,
            patch_log: VecDeque::new(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.version += 1;
        self.client_context = None;
        self.meta = None;
        self.rendered_providers.clear();
        self.dirty = DirtyState::Full { refresh_meta: true };
        self.snapshot = None;
        self.patch_log.clear();
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
    pub(crate) fn is_clean(&self) -> bool {
        self.dirty == DirtyState::Clean
    }

    #[cfg_attr(not(all(target_arch = "wasm32", target_os = "wasi")), allow(dead_code))]
    pub(crate) fn ensure_min_version(&mut self, min_version: u64) {
        if self.version < min_version {
            self.version = min_version;
        }
    }

    pub(crate) fn apply_sync_op(&mut self, op: &SyncOp) -> bool {
        match op {
            SyncOp::Patch(event) => {
                self.on_patch_event(event.clone());
                true
            }
            SyncOp::Slot(event) => {
                self.on_slot_updated(event.clone());
                true
            }
            SyncOp::Stream => self.on_stream_event(),
            SyncOp::UiUpdated(value) => self.on_ui_updated(value.as_ref()),
            SyncOp::Domain { refresh_meta } => {
                self.on_domain_invalidation(*refresh_meta);
                true
            }
        }
    }

    pub(crate) fn on_ui_updated(&mut self, value: Option<&Value>) -> bool {
        let Some(val) = value else {
            self.on_domain_invalidation(true);
            return true;
        };
        let kind = string_field(val, "kind");
        if matches!(kind.as_deref(), Some("stream" | "exec_stream")) {
            return self.on_stream_event();
        }
        if is_structural_kind(kind.as_deref()) {
            self.on_domain_invalidation(true);
            return true;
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
            return true;
        }
        let has_domain_scope = kind.is_some() || session_id.is_some() || plugin_id.is_some();
        self.on_domain_invalidation(!has_domain_scope);
        true
    }

    pub(crate) fn on_domain_invalidation(&mut self, refresh_meta: bool) {
        self.version += 1;
        self.patch_log.clear();
        self.snapshot = None;
        if refresh_meta {
            self.meta = None;
            self.rendered_providers.clear();
            self.dirty = DirtyState::Full { refresh_meta: true };
        } else if !matches!(self.dirty, DirtyState::Full { refresh_meta: true }) {
            self.dirty = DirtyState::Full {
                refresh_meta: false,
            };
        }
    }

    pub(crate) fn on_stream_event(&mut self) -> bool {
        let Some(cached_meta) = &self.meta else {
            self.on_domain_invalidation(false);
            return true;
        };
        if cached_meta.meta.providers.is_empty() {
            return false;
        }
        let legacy: BTreeSet<String> = cached_meta
            .meta
            .providers
            .iter()
            .filter(|provider| !provider.scoped_invalidation)
            .map(|provider| provider.id.clone())
            .collect();
        if legacy.is_empty() {
            return false;
        }
        self.mark_providers_dirty(legacy, None, None);
        true
    }

    pub(crate) fn on_slot_updated(&mut self, event: UiSlotUpdatedEvent) {
        let has_scope =
            event.slot_id.is_some() || event.surface_id.is_some() || event.plugin_id.is_some();
        if !has_scope {
            self.on_domain_invalidation(false);
            return;
        }
        let target_providers = self.resolve_dirty_providers(&event);
        if target_providers.is_empty() {
            self.on_domain_invalidation(false);
            return;
        }
        self.mark_providers_dirty(target_providers, event.slot_id, event.plugin_id);
    }

    pub(crate) fn on_patch_event(&mut self, event: UiPatchEvent) {
        if event.ops.is_empty() {
            return;
        }
        if self.try_apply_live_patch(&event.ops) {
            return;
        }
        self.on_slot_updated(UiSlotUpdatedEvent {
            plugin_id: event.plugin_id,
            surface_id: None,
            slot_id: event.slot_id,
            session_id: None,
            kind: Some("patch_fallback".to_owned()),
        });
    }

    fn try_apply_live_patch(&mut self, ops: &[UiPatchOp]) -> bool {
        if self.dirty != DirtyState::Clean {
            return false;
        }
        let Some(snap) = self.snapshot.as_mut() else {
            return false;
        };
        if !is_fresh(snap.built_at_ms) {
            return false;
        }
        let data = Arc::make_mut(&mut snap.data);
        let Some(root) = data.root.as_mut() else {
            return false;
        };
        if !apply_patch_ops(root, ops) {
            return false;
        }
        for surface in &mut data.surfaces {
            let _ = apply_patch_ops(&mut surface.root, ops);
        }
        for surface in self.rendered_providers.values_mut() {
            let _ = apply_patch_ops(&mut surface.root, ops);
        }
        let base_version = snap.version;
        self.version += 1;
        let next_version = self.version;
        snap.version = next_version;
        data.version = next_version;
        snap.built_at_ms = now_epoch_ms();
        snap.bytes = None;
        self.push_patch(UiPatch {
            base_version,
            version: next_version,
            ops: ops.to_vec(),
        });
        true
    }

    fn push_patch(&mut self, patch: UiPatch) {
        if self.patch_log.len() >= MAX_PATCH_LOG {
            self.patch_log.pop_front();
        }
        self.patch_log.push_back(patch);
    }

    fn resolve_dirty_providers(&self, event: &UiSlotUpdatedEvent) -> BTreeSet<String> {
        let Some(cached_meta) = &self.meta else {
            return BTreeSet::new();
        };
        let mut providers = BTreeSet::new();
        for provider in &cached_meta.meta.providers {
            let surface_match = event.surface_id.as_deref() == Some(provider.id.as_str());
            let plugin_match = event.plugin_id.as_deref() == Some(provider.plugin_id.as_str());
            let slot_delegate = event.slot_id.is_some() && provider.scoped_invalidation;
            if surface_match || plugin_match || slot_delegate {
                providers.insert(provider.id.clone());
            }
        }
        if providers.is_empty() && event.slot_id.is_some() {
            for provider in &cached_meta.meta.providers {
                providers.insert(provider.id.clone());
            }
        }
        providers
    }

    fn mark_providers_dirty(
        &mut self,
        target_providers: BTreeSet<String>,
        slot_id: Option<String>,
        plugin_id: Option<String>,
    ) {
        self.version += 1;
        self.patch_log.clear();
        self.snapshot = None;
        match &mut self.dirty {
            DirtyState::Full { .. } => {}
            DirtyState::Scoped {
                providers,
                slots,
                plugins,
            } => {
                providers.extend(target_providers);
                if let Some(slot) = slot_id {
                    slots.insert(slot);
                }
                if let Some(plugin) = plugin_id {
                    plugins.insert(plugin);
                }
            }
            DirtyState::Clean => {
                let mut slots = BTreeSet::new();
                if let Some(slot) = slot_id {
                    slots.insert(slot);
                }
                let mut plugins = BTreeSet::new();
                if let Some(plugin) = plugin_id {
                    plugins.insert(plugin);
                }
                self.dirty = DirtyState::Scoped {
                    providers: target_providers,
                    slots,
                    plugins,
                };
            }
        }
    }

    pub(crate) fn try_get_snapshot_bytes(
        &mut self,
        include_surfaces: bool,
        client_context: Option<&UiClientContext>,
    ) -> Option<Vec<u8>> {
        if self.client_context.as_ref() != client_context || self.dirty != DirtyState::Clean {
            return None;
        }
        let snap = self.snapshot.as_mut()?;
        if snap.include_surfaces != include_surfaces || !is_fresh(snap.built_at_ms) {
            return None;
        }
        if let Some(bytes) = &snap.bytes {
            return Some(bytes.to_vec());
        }
        let serialized = serde_json::to_vec(snap.data.as_ref()).ok()?;
        snap.bytes = Some(Arc::from(serialized.as_slice()));
        Some(serialized)
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn try_get_update_bytes(
        &mut self,
        since_version: Option<u64>,
        include_surfaces: bool,
        client_context: Option<&UiClientContext>,
    ) -> Option<Vec<u8>> {
        if self.client_context.as_ref() != client_context || self.dirty != DirtyState::Clean {
            return None;
        }
        let (snap_version, built_at_ms, snap_include) = {
            let snap = self.snapshot.as_ref()?;
            (snap.version, snap.built_at_ms, snap.include_surfaces)
        };
        if snap_include != include_surfaces || !is_fresh(built_at_ms) {
            return None;
        }
        if let Some(since) = since_version
            && since > 0
        {
            if since == snap_version {
                return serde_json::to_vec(&UiUpdateRes::Unchanged {
                    version: snap_version,
                })
                .ok();
            }
            if let Some(patch) = self.coalesce_patches_since(since, snap_version) {
                return serde_json::to_vec(&UiUpdateRes::Patch { patch }).ok();
            }
        }
        let snap = self.snapshot.as_mut()?;
        let raw = if let Some(bytes) = &snap.bytes {
            bytes.clone()
        } else {
            let serialized = serde_json::to_vec(snap.data.as_ref()).ok()?;
            let arc: Arc<[u8]> = Arc::from(serialized.as_slice());
            snap.bytes = Some(Arc::clone(&arc));
            arc
        };
        let mut out = Vec::with_capacity(raw.len() + 32);
        out.extend_from_slice(br#"{"kind":"snapshot","snapshot":"#);
        out.extend_from_slice(&raw);
        out.push(b'}');
        Some(out)
    }

    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub(crate) fn try_get_snapshot(
        &self,
        include_surfaces: bool,
        client_context: Option<&UiClientContext>,
    ) -> Option<Arc<UiSnapshot>> {
        if self.client_context.as_ref() != client_context || self.dirty != DirtyState::Clean {
            return None;
        }
        let snap = self.snapshot.as_ref()?;
        if snap.include_surfaces != include_surfaces || !is_fresh(snap.built_at_ms) {
            return None;
        }
        Some(Arc::clone(&snap.data))
    }

    pub(crate) fn try_get_update(
        &self,
        since_version: Option<u64>,
        include_surfaces: bool,
        client_context: Option<&UiClientContext>,
    ) -> Option<UiUpdateRes> {
        if self.client_context.as_ref() != client_context || self.dirty != DirtyState::Clean {
            return None;
        }
        let snap = self.snapshot.as_ref()?;
        if snap.include_surfaces != include_surfaces || !is_fresh(snap.built_at_ms) {
            return None;
        }
        if let Some(since) = since_version
            && since > 0
        {
            if since == snap.version {
                return Some(UiUpdateRes::Unchanged {
                    version: snap.version,
                });
            }
            if let Some(patch) = self.coalesce_patches_since(since, snap.version) {
                return Some(UiUpdateRes::Patch { patch });
            }
        }
        Some(UiUpdateRes::Snapshot {
            snapshot: Box::new((*snap.data).clone()),
        })
    }

    fn coalesce_patches_since(&self, since: u64, current: u64) -> Option<UiPatch> {
        if since >= current || self.patch_log.is_empty() {
            return None;
        }
        let mut expected = since;
        let mut ops = Vec::new();
        for entry in &self.patch_log {
            if entry.version <= since {
                continue;
            }
            if entry.base_version != expected {
                return None;
            }
            coalesce_patch_ops(&mut ops, &entry.ops);
            expected = entry.version;
        }
        if expected != current {
            return None;
        }
        Some(UiPatch {
            base_version: since,
            version: current,
            ops,
        })
    }

    pub(crate) fn plan_build(&mut self, client_context: Option<UiClientContext>) -> BuildPlan {
        if self.client_context != client_context {
            self.client_context.clone_from(&client_context);
            self.rendered_providers.clear();
            self.on_domain_invalidation(false);
        }
        let cached_meta = self
            .meta
            .as_ref()
            .filter(|entry| {
                is_fresh(entry.loaded_at_ms)
                    && !matches!(self.dirty, DirtyState::Full { refresh_meta: true })
            })
            .map(|entry| entry.meta.clone());
        let (dirty_providers, render_req) = match &self.dirty {
            DirtyState::Scoped {
                providers,
                slots,
                plugins,
            } if cached_meta.is_some() => (
                Some(providers.clone()),
                UiRenderReq {
                    dirty_slots: slots.iter().cloned().collect(),
                    dirty_plugins: plugins.iter().cloned().collect(),
                    client_context,
                    bypass_cache: false,
                },
            ),
            _ => (
                None,
                UiRenderReq {
                    client_context,
                    ..UiRenderReq::default()
                },
            ),
        };
        let cached_providers = match &dirty_providers {
            Some(dirty) => self
                .rendered_providers
                .iter()
                .filter(|(id, _)| !dirty.contains(id.as_str()))
                .map(|(id, surface)| (id.clone(), surface.clone()))
                .collect(),
            None => BTreeMap::new(),
        };
        BuildPlan {
            version: self.version,
            cached_meta,
            cached_providers,
            dirty_providers,
            render_req,
        }
    }

    pub(crate) fn finish_build(&mut self, done: CompletedBuild) {
        if self.version != done.version || done.snapshot.root.is_none() {
            return;
        }
        let now = now_epoch_ms();
        self.meta = Some(CachedMeta {
            meta: done.meta,
            loaded_at_ms: now,
        });
        self.rendered_providers = done.rendered_providers;
        self.dirty = DirtyState::Clean;
        self.patch_log.clear();
        self.snapshot = Some(CachedSnapshot {
            version: done.version,
            include_surfaces: done.include_surfaces,
            built_at_ms: now,
            data: done.snapshot,
            bytes: done.bytes,
        });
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

fn string_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}
