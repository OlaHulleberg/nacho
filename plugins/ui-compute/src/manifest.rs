use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui-compute";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const UI_SERVICE: &str = "service.ui.compute";
pub(crate) const OVERLAY_SERVICE: &str = "service.ui.compute.overlay";
pub(crate) const PROVIDES: [&str; 2] = [UI_SERVICE, OVERLAY_SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
pub(crate) const NAMESPACE: &str = "ui_compute";
pub(crate) const STATE_KEY: &str = "state";
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const SETTINGS_SECTION_ID: &str = "agents";
pub(crate) const SETTINGS_SLOT: &str = "settings:agents";
pub(crate) const SETTINGS_ORDER: i32 = 10;
pub(crate) const OVERLAY_SLOT: &str = "overlay";
pub(crate) const REPLACED_SECTIONS: [&str; 5] =
    ["models", "runtimes", "sandboxes", "acp-agents", "compute"];
