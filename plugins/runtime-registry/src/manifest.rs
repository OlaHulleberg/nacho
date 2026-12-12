use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.runtime.registry";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::RUNTIMES];
pub(crate) const REQUIRES: [&str; 1] = [services::STORAGE];
pub(crate) const NAMESPACE: &str = "runtimes";
pub(crate) const THREADS_NAMESPACE: &str = "runtime_threads";
pub(crate) const TARGETS_KEY: &str = "targets";
pub(crate) const DEFAULT_KEY: &str = "default";
pub(crate) const DISABLED_KEY: &str = "disabled";
pub(crate) const LOCAL: &str = "local";
