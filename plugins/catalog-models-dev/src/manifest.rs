use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.catalog.models-dev";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = services::MODEL_CATALOG;
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::STORAGE, services::HTTP];
pub(crate) const REFRESH_TOPIC: &str = "model_catalog.refresh";
