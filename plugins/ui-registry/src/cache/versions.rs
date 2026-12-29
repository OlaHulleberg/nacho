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

