use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.usage";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const PROVIDES: [&str; 1] = [services::USAGE];
pub(crate) const REQUIRES: [&str; 3] = [services::STORAGE, services::UI, UI_SHELL_SERVICE];
pub(crate) const VIEW_ID: &str = "usage";
pub(crate) const VIEW_SLOT: &str = "view:usage";
pub(crate) const VIEW_PRIORITY: i32 = 50;
pub(crate) const SURFACE_ID: &str = "nacho.usage.view";
pub(crate) const NAMESPACE: &str = "usage";
pub(crate) const STATE_KEY: &str = "view_state";
pub(crate) const RECORDS_KEY: &str = "records";
pub(crate) const LIMITS_KEY: &str = "limits";
pub(crate) const REFRESH_LIMITS_TOPIC: &str = "usage.refresh_limits";
