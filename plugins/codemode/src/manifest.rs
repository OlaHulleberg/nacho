use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.codemode";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 2] = [services::WORKSPACE, services::CODEMODE];
pub(crate) const REQUIRES: [&str; 2] = [services::STORAGE, services::EXEC];
