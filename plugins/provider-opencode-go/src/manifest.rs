use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.provider.opencode-go";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const SERVICE: &str = "service.provider.opencode-go";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::PROVIDERS, services::LLM];
