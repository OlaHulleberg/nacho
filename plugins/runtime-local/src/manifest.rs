use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.runtime.local";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.runtime.local";
pub(crate) const RUNTIME_ID: &str = "local";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::RUNTIMES, services::LOOP];