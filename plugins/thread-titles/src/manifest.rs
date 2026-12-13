use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.thread-titles";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const UI_SERVICE: &str = "service.ui.thread_titles";
pub(crate) const PROVIDES: [&str; 2] = [services::THREAD_TITLES, UI_SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
pub(crate) const SHELL: &str = "service.ui.shell";
pub(crate) const SLOT: &str = "settings:thread-titles";
pub(crate) const SURFACE: &str = "nacho.thread-titles.settings";
