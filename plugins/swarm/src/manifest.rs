use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.swarm";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::SWARM];
pub(crate) const REQUIRES: [&str; 3] = [services::STORAGE, services::SESSION, services::TOOLS];
