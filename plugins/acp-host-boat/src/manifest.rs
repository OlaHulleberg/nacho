use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.acp-host-boat";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const HOST_ID: &str = "boat";
pub(crate) const SERVICE: &str = "service.acp_host.boat";
pub(crate) const UPDATE_SERVICE: &str = "service.update_provider.acp_proxy";
pub(crate) const PROVIDES: [&str; 2] = [SERVICE, UPDATE_SERVICE];
pub(crate) const REQUIRES: [&str; 3] = [services::STORAGE, services::ACP_REMOTE, services::HTTP];
pub(crate) const NAMESPACE: &str = "acp_host_boat";
pub(crate) const CONFIG_KEY: &str = "config";
pub(crate) const STATE_KEY: &str = "vm_state";
pub(crate) const DEFAULT_MACHINE_TYPE: &str = "small";
pub(crate) const DEFAULT_PROXY_PORT: u16 = 7430;
