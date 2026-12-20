use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.web-search.tavily";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.web_search_provider.tavily";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 1] = [services::HTTP];
