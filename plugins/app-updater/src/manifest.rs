use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.app-updater";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const UI_SERVICE: &str = "service.ui.app_updater";
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const ADVANCED_SLOT: &str = "settings:updates-advanced";
pub(crate) const SETTINGS_SLOT: &str = "settings:updates";
pub(crate) const STATUS_BAR_SLOT: &str = "status_bar";
pub(crate) const SIDEBAR_FOOTER_SLOT: &str = "sidebar_footer";
pub(crate) const SIDEBAR_FOOTER_COMPACT_SLOT: &str = "sidebar_footer_compact";
pub(crate) const SIDEBAR_UPDATES_ID: &str = "nacho.app-updater.sidebar-updates";
pub(crate) const SIDEBAR_UPDATES_COMPACT_ID: &str = "nacho.app-updater.sidebar-updates-compact";
pub(crate) const AUTO_CHECK_TOPIC: &str = "app_updater.auto_check";
pub(crate) const NAMESPACE: &str = "app_updater";
pub(crate) const STATE_KEY: &str = "state";
pub(crate) const PROVIDES: [&str; 1] = [UI_SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];

pub(crate) const DEFAULT_FEED_URL: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/desktop-latest/latest.json";

pub(crate) const DEFAULT_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDA5MzI1NzNEQzQ3RjIwODMKUldTRElIL0VQVmN5Q2I0QitqczVkQS9EVFBqK0krc2JjZ3NFRHRhOGpuaXA1NFhpZlpGRVRUNm4K";

pub(crate) fn default_pubkey() -> &'static str {
    option_env!("NACHO_UPDATER_PUBKEY")
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(DEFAULT_PUBKEY)
}
pub(crate) const PERIODIC_TOPIC: &str = "app_updater.periodic";
pub(crate) const QUEUE_TOPIC: &str = "app_updater.queue";
pub(crate) const RETRY_TOPIC: &str = "app_updater.retry";
