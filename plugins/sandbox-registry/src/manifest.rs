use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.sandbox-registry";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const UI_SERVICE: &str = "service.ui.sandboxes";
pub(crate) const PROVIDES: [&str; 2] = [services::SANDBOXES, UI_SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
pub(crate) const NAMESPACE: &str = "sandbox_registry";
pub(crate) const USAGE_NAMESPACE: &str = "sandbox_usage";
pub(crate) const SESSIONS_NAMESPACE: &str = "sandbox_sessions";
pub(crate) const PROVIDERS_KEY: &str = "providers";
pub(crate) const POOL_CONFIG_KEY: &str = "pool_config";
pub(crate) const RR_COUNTER_KEY: &str = "rr_counter";
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const SETTINGS_SECTION_ID: &str = "sandboxes";
pub(crate) const SETTINGS_SLOT: &str = "settings:sandboxes";
pub(crate) const REFRESH_CLOUD_LIST_TOPIC: &str = "sandbox_registry.refresh_cloud_list";
