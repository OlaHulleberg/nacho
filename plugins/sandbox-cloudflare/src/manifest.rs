use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.sandbox-cloudflare";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDER_ID: &str = "cloudflare";
pub(crate) const SERVICE: &str = "service.sandbox.cloudflare";
pub(crate) const BACKEND_SERVICE: &str = "service.cf_container_backend";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::STORAGE, services::SANDBOXES];
pub(crate) const NAMESPACE: &str = "sandbox_cloudflare";
pub(crate) const CONFIG_KEY: &str = "config";
pub(crate) const DEFAULT_PRESET: &str = "standard";
#[allow(dead_code)]
pub(crate) const ICON_SVG: &str = include_str!("../icon.svg");
