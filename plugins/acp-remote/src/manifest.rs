use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.acp-remote";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const PROVIDER_ID: &str = "acp-remote";
pub(crate) const STATIC_HOST_ID: &str = "http";
pub(crate) const UI_SERVICE: &str = "service.ui.acp_remote";
pub(crate) const PROVIDES: [&str; 2] = [services::ACP_REMOTE, UI_SERVICE];
pub(crate) const REQUIRES: [&str; 2] = [services::STORAGE, services::HTTP];
pub(crate) const NAMESPACE: &str = "acp_remote";
pub(crate) const MCP_TOKENS_NAMESPACE: &str = "mcp_turn_tokens";
pub(crate) const HOSTS_KEY: &str = "hosts";
pub(crate) const HARNESSES_KEY: &str = "harnesses";
pub(crate) const CONFIG_KEY: &str = "config";
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const SETTINGS_SECTION_ID: &str = "acp-agents";
pub(crate) const SETTINGS_SLOT: &str = "settings:acp-agents";
