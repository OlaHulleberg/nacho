use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.sandbox-boat";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDER_ID: &str = "boat";
pub(crate) const SERVICE: &str = "service.sandbox.boat";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 3] = [services::STORAGE, services::SANDBOXES, services::HTTP];
pub(crate) const NAMESPACE: &str = "sandbox_boat";
pub(crate) const SESSIONS_NAMESPACE: &str = "sandbox_boat_sessions";
pub(crate) const CONFIG_KEY: &str = "config";
pub(crate) const DEFAULT_API_BASE: &str = "https://boat.dev/api/v1";
pub(crate) const DEFAULT_MACHINE_TYPE: &str = "small";
pub(crate) const DEFAULT_TTL_SECONDS: u64 = 60;
pub(crate) const WORKSPACE_ROOT: &str = "/home/user/workspace";
