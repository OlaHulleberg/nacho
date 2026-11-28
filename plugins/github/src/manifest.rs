use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.github";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const PROVIDES: [&str; 1] = [services::GITHUB];
pub(crate) const REQUIRES: [&str; 3] = [services::STORAGE, services::HTTP, services::TOOLS];
pub(crate) const DEFAULT_API_BASE: &str = "https://api.github.com";
