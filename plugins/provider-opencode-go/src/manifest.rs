use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.provider.opencode-go";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.provider.opencode-go";
pub(crate) const USAGE_LIMITS_SERVICE: &str = "service.usage_limits.opencode-go";
pub(crate) const SOURCE_ID: &str = "opencode-go";
pub(crate) const SOURCE_LABEL: &str = "OpenCode Go";
pub(crate) const HOST_ID: &str = "direct";
pub(crate) const PROVIDES: [&str; 2] = [SERVICE, USAGE_LIMITS_SERVICE];
pub(crate) const REQUIRES: [&str; 3] = [services::PROVIDERS, services::LLM, services::HTTP];
