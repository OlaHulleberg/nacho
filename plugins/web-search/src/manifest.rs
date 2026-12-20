use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.web-search";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::WEB_SEARCH];
pub(crate) const REQUIRES: [&str; 1] = [services::TOOLS];
pub(crate) const TOOL_NAME: &str = "web_search";
