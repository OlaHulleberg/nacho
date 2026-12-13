use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use nacho_contracts::ui::{
    UiNode, UiPatchEvent, UiRenderReq, UiSlotUpdatedEvent, apply_patch_ops,
};

use crate::extensions::CachedSlotMeta;

const CACHE_TTL: Duration = Duration::from_secs(2);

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
    loaded_at: Instant,
}

pub(crate) struct SlotCache {
    version: u64,
    slots: BTreeMap<String, Vec<UiNode>>,
    meta: Option<CachedMetaEntry>,
    dirty: ShellDirty,
}

impl SlotCache {
    pub(crate) fn new() -> Self {
        Self {
            version: 1,
            slots: BTreeMap::new(),
            meta: None,
            dirty: ShellDirty::Full,
        }
    }

    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    pub(crate) fn mark_all_dirty(&mut self) {
        self.version += 1;
        self.slots.clear();
        self.meta = None;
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
            .filter(|entry| entry.loaded_at.elapsed() < CACHE_TTL)
            .map(|entry| entry.meta.clone())
    }

    pub(crate) fn on_slot_updated(&mut self, event: UiSlotUpdatedEvent) {
        let mut target_slots = BTreeSet::new();
        if let Some(slot) = event.slot_id {
            target_slots.insert(slot);
        }
        let mut target_plugins = BTreeSet::new();
        if let Some(plugin_id) = event.plugin_id {
            if let Some(entry) = &self.meta {
                for provider in &entry.meta.providers {
                    if provider.plugin_id == plugin_id {
                        target_slots.insert(provider.slot.clone());
                    }
                }
                for surface in &entry.meta.surfaces {
                    if surface.plugin_id == plugin_id {
                        target_slots.insert(surface.slot.clone());
                    }
                }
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
            && apply_to_slice(nodes, &event.ops)
        {
            return;
        }
        for nodes in self.slots.values_mut() {
            if apply_to_slice(nodes, &event.ops) {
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
            return;
        }
        let slots: BTreeSet<String> = req.dirty_slots.iter().cloned().collect();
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

    pub(crate) fn slot_if_clean(&self, slot: &str) -> Option<Vec<UiNode>> {
        if matches!(self.dirty, ShellDirty::Full) {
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
        self.slots.get(slot).cloned()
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

    pub(crate) fn store_slot(&mut self, version: u64, slot: &str, nodes: Vec<UiNode>) {
        if self.version != version {
            return;
        }
        self.slots.insert(slot.to_owned(), nodes);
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
            loaded_at: Instant::now(),
        });
        self.dirty = ShellDirty::Clean;
    }
}

fn apply_to_slice(nodes: &mut [UiNode], ops: &[nacho_contracts::ui::UiPatchOp]) -> bool {
    for node in nodes.iter_mut().rev() {
        if apply_patch_ops(node, ops) {
            return true;
        }
    }
    false
}
