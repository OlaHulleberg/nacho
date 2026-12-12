use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.durable-loop";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::LOOP];
pub(crate) const REQUIRES: [&str; 3] = [services::SESSION, services::LLM, services::CODEMODE];
