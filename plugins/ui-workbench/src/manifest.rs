use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui.workbench";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.ui.workbench";
pub(crate) const SLOT_ID: &str = "right_drawer";
pub(crate) const CACHE_NAMESPACE: &str = "workbench_cache";
pub(crate) const REFRESH_TOPIC: &str = "ui_workbench.refresh_status";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 5] = [
    services::STORAGE,
    services::WORKSPACE,
    services::PROJECTS,
    services::UI,
    "service.ui.shell",
];