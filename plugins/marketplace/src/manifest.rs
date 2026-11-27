use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.marketplace";
pub(crate) const VERSION: &str = if cfg!(feature = "v2") {
    "2.0.0"
} else {
    "1.0.0"
};
pub(crate) const PROVIDES: [&str; 1] = [services::MARKETPLACE];
pub(crate) const REQUIRES: [&str; 3] =
    [services::STORAGE, services::HTTP, services::KERNEL_CONTROL];
pub(crate) const INSTALLED_NAMESPACE: &str = "marketplace_installed";
pub(crate) const CATALOG_NAMESPACE: &str = "marketplace_catalog";
pub(crate) const CONFIG_NAMESPACE: &str = "marketplace_config";
pub(crate) const DEFAULT_REGISTRY_URL: &str =
    "https://nacho-marketplace-cf.ola-hulleberg.workers.dev/index.json";
pub(crate) const SURFACE_ID: &str = "marketplace.panel";
pub(crate) const SURFACE_PRIORITY: i32 = 50;
pub(crate) const THEME_PRIORITY: i32 = 20;
