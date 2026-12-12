use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.tools.core";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::TOOLS];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
