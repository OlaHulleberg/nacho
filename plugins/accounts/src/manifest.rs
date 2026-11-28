use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.accounts";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const PROVIDES: [&str; 1] = [services::ACCOUNTS];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
