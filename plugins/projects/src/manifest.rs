use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.projects";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::PROJECTS];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
