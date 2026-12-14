use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui-onboarding";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const UI_SERVICE: &str = "service.ui.onboarding";
pub(crate) const PROVIDES: [&str; 1] = [UI_SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
pub(crate) const SHELL: &str = "service.ui.shell";
pub(crate) const SURFACE: &str = "nacho.ui-onboarding.startup";
