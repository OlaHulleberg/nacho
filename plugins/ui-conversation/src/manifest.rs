use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui.conversation";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.ui.conversation";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 5] = [
    services::STORAGE,
    services::SESSION,
    services::LOOP,
    services::UI,
    "service.ui.shell",
];