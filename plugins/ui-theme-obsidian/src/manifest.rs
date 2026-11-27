use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui.theme-obsidian";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const SERVICE: &str = "service.ui.theme";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::STORAGE, services::UI];
