use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.provider.deepseek";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.provider.deepseek";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::PROVIDERS, services::LLM];
