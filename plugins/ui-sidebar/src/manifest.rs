use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui.sidebar";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const SERVICE: &str = "service.ui.sidebar";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 5] = [
    services::STORAGE,
    services::SESSION,
    services::PROJECTS,
    services::RUNTIMES,
    services::UI,
];