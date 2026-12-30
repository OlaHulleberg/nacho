use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui.channels";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.ui.channels";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 4] = [
    services::CHANNELS,
    services::STORAGE,
    services::UI,
    "service.ui.shell",
];
