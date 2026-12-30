use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.acp-remote";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDER_ID: &str = "acp-remote";
pub(crate) const STATIC_HOST_ID: &str = "http";
pub(crate) const UI_SERVICE: &str = "service.ui.acp_remote";
pub(crate) const UPDATE_SERVICE: &str = "service.update_provider.harnesses";
pub(crate) const PROVIDES: [&str; 3] = [services::ACP_REMOTE, UI_SERVICE, UPDATE_SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::STORAGE, services::HTTP];
pub(crate) const NAMESPACE: &str = "acp_remote";
pub(crate) const MCP_TOKENS_NAMESPACE: &str = "mcp_turn_tokens";
pub(crate) const HOSTS_KEY: &str = "hosts";
pub(crate) const HARNESSES_KEY: &str = "harnesses";
pub(crate) const CONFIG_KEY: &str = "config";
pub(crate) const AUTO_VERSION_CHECK_TOPIC: &str = "acp_remote.auto_version_check";
pub(crate) const CLEAR_UPDATE_NOTICE_TOPIC: &str = "acp_remote.clear_update_notice";
pub(crate) const REFRESH_CLOUD_LIST_TOPIC: &str = "acp_remote.refresh_cloud_list";
pub(crate) const SYNC_STALE_STATUS_TOPIC: &str = "acp_remote.sync_stale_status";
