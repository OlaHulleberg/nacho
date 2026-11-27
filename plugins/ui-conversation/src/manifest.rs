use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.ui.conversation";
pub(crate) const VERSION: &str = "0.1.0";
pub(crate) const SERVICE: &str = "service.ui.conversation";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 10] = [
    services::STORAGE,
    services::SESSION,
    services::LOOP,
    services::WORKSPACE,
    services::UI,
    services::PROVIDERS,
    services::PROJECTS,
    services::RUNTIMES,
    services::KERNEL_CONTROL,
    services::MARKETPLACE,
];