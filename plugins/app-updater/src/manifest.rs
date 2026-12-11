use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.app-updater";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const UI_SERVICE: &str = "service.ui.app_updater";
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const SETTINGS_SECTION_ID: &str = "updates";
pub(crate) const SETTINGS_SLOT: &str = "settings.updates";
pub(crate) const STATUS_BAR_SLOT: &str = "status_bar";
pub(crate) const AUTO_CHECK_TOPIC: &str = "app_updater.auto_check";
pub(crate) const NAMESPACE: &str = "app_updater";
pub(crate) const STATE_KEY: &str = "state";
pub(crate) const PROVIDES: [&str; 1] = [UI_SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];

pub(crate) const DEFAULT_FEED_URL: &str =
    "https://github.com/OlaHulleberg/nacho/releases/download/desktop-latest/latest.json";

pub(crate) fn default_pubkey() -> &'static str {
    option_env!("NACHO_UPDATER_PUBKEY").unwrap_or("")
}
