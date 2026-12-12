use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui.workbench";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.ui.workbench";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 5] = [
    services::STORAGE,
    services::WORKSPACE,
    services::PROJECTS,
    services::UI,
    "service.ui.shell",
];