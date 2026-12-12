use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.providers";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = services::PROVIDERS;
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];