use super::RegistryCache;
use nacho_sdk::PluginError;

const BLOCK_SIZE: u64 = 1 << 20;
const MAX_SAFE_VERSION: u64 = (1 << 53) - 1;

impl RegistryCache {
    pub(crate) fn version_block_floor(&self, since: Option<u64>) -> Option<u64> {
        let exhausted = self.version.saturating_add(1) >= self.version_block_end;
        let newer_guest = since.is_some_and(|v| v > self.version && v <= MAX_SAFE_VERSION);
        (exhausted || newer_guest).then(|| self.version.div_ceil(BLOCK_SIZE))
    }

    pub(crate) fn start_version_block(&mut self, block: u64) -> Result<(), PluginError> {
        if block > MAX_SAFE_VERSION / BLOCK_SIZE || block < self.version.div_ceil(BLOCK_SIZE) {
            return Err(PluginError::new(
                "version_range",
                "Invalid UI version block",
            ));
        }
        self.version = block * BLOCK_SIZE;
        self.version_block_end = self.version + BLOCK_SIZE;
        self.on_domain_invalidation(false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::CompletedBuild;
    use crate::snapshot::RegistryMeta;
    use nacho_contracts::ui::{
        UiClientContext, UiNode, UiPatchEvent, UiPatchOp, UiSnapshot, UiUpdateRes,
    };

    fn snapshot(cache: &mut RegistryCache, context: &UiClientContext) -> u64 {
        let version = cache.plan_build(Some(context.clone())).version;
        cache.finish_build(CompletedBuild {
            version,
            meta: RegistryMeta {
                providers: vec![],
                surfaces: vec![],
                keybindings: vec![],
                layout: Default::default(),
                theme: Default::default(),
            },
            rendered_providers: Default::default(),
            snapshot: UiSnapshot {
                version,
                root: Some(UiNode::Markdown {
                    id: "text".into(),
                    content: context.os.clone(),
                    stream_smooth: false,
                }),
                ..Default::default()
            },
            include_surfaces: false,
        });
        version
    }

    #[test]
    fn serialized_updates_require_the_building_client_context() {
        let mut cache = RegistryCache::new();
        cache.start_version_block(1).unwrap();
        let desktop = UiClientContext {
            os: "linux".into(),
            ..Default::default()
        };
        let mobile = UiClientContext {
            os: "android".into(),
            ..Default::default()
        };
        let version = snapshot(&mut cache, &desktop);
        for since in [None, Some(version)] {
            assert!(
                cache
                    .try_get_update_bytes(since, false, Some(&desktop))
                    .is_some()
            );
            assert!(
                cache
                    .try_get_update_bytes(since, false, Some(&mobile))
                    .is_none()
            );
            assert!(cache.try_get_update_bytes(since, false, None).is_none());
        }
    }

    #[test]
    fn pooled_guests_never_acknowledge_or_patch_another_instances_version() {
        let mut first = RegistryCache::new();
        let mut second = RegistryCache::new();
        assert_eq!(first.version_block_floor(None), Some(1));
        first.start_version_block(1).unwrap();
        second.start_version_block(2).unwrap();
        let mobile = UiClientContext {
            os: "android".into(),
            ..Default::default()
        };
        let desktop = UiClientContext {
            os: "linux".into(),
            ..Default::default()
        };
        let a = snapshot(&mut first, &mobile);
        let b = snapshot(&mut second, &desktop);
        assert!(b > a);
        assert!(matches!(
            second.try_get_update(Some(a), false, Some(&desktop)),
            Some(UiUpdateRes::Snapshot { .. })
        ));
        second.on_patch_event(UiPatchEvent {
            ops: vec![UiPatchOp::SetMarkdownContent {
                id: "text".into(),
                content: "!".into(),
                append: true,
            }],
            ..Default::default()
        });
        assert_eq!(second.version_block_floor(Some(b)), None);
        assert!(matches!(
            second.try_get_update(Some(b), false, Some(&desktop)),
            Some(UiUpdateRes::Patch { patch }) if patch.base_version == b && patch.version > b
        ));
        assert!(matches!(
            second.try_get_update(Some(a), false, Some(&desktop)),
            Some(UiUpdateRes::Snapshot { .. })
        ));
        assert!(
            second
                .try_get_update(Some(b), false, Some(&mobile))
                .is_none()
        );
        assert!(first.version_block_floor(Some(b)).is_some());
        first.start_version_block(3).unwrap();
        assert!(snapshot(&mut first, &mobile) > b);
    }

    #[test]
    fn renewal_precedes_context_change_and_stays_javascript_safe() {
        let mut cache = RegistryCache::new();
        cache.start_version_block(1).unwrap();
        cache.ensure_min_version(2 * BLOCK_SIZE - 1);
        assert_eq!(cache.version_block_floor(None), Some(2));
        cache
            .start_version_block(MAX_SAFE_VERSION / BLOCK_SIZE)
            .unwrap();
        assert!(cache.plan_build(Some(UiClientContext::default())).version <= MAX_SAFE_VERSION);
        assert!(
            cache
                .start_version_block(MAX_SAFE_VERSION / BLOCK_SIZE + 1)
                .is_err()
        );
    }
}
