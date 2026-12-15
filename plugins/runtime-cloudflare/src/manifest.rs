use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.runtime.cloudflare";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.runtime.cloudflare";
pub(crate) const RUNTIME_ID: &str = "cloudflare";
pub(crate) const UPDATE_SERVICE: &str = "service.update_provider.worker";
pub(crate) const PROVIDES: [&str; 2] = [SERVICE, UPDATE_SERVICE];
pub(crate) const REQUIRES: [&str; 3] = [services::STORAGE, services::RUNTIMES, services::HTTP];
pub(crate) const NAMESPACE: &str = "runtime_cf";
pub(crate) const PENDING_CONFIG_KEY: &str = "pending_config";
pub(crate) const CONFIG_KEY: &str = "config";
pub(crate) const INVENTORY_KEY: &str = "inventory";
pub(crate) const UPDATE_UI_KEY: &str = "update_ui";
pub(crate) const LOCAL: &str = "local";
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const UI_COMPUTE_SERVICE: &str = "service.ui.compute";
pub(crate) const SIDEBAR_FOOTER_SLOT: &str = "sidebar_footer";
pub(crate) const SIDEBAR_FOOTER_COMPACT_SLOT: &str = "sidebar_footer_compact";
pub(crate) const SIDEBAR_UPDATES_ID: &str = "nacho.runtime.cloudflare.sidebar-updates";
pub(crate) const SIDEBAR_UPDATES_COMPACT_ID: &str =
    "nacho.runtime.cloudflare.sidebar-updates-compact";
pub(crate) const CLEAR_UPDATE_NOTICE_TOPIC: &str = "runtime_cloudflare.clear_update_notice";