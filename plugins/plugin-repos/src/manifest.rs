use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.plugin-repos";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = services::PLUGIN_REPOS;
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 3] = [
    services::STORAGE,
    services::HTTP,
    services::KERNEL_CONTROL,
];
pub(crate) const OFFICIAL_REPO_ID: &str = "nacho-official";
pub(crate) const OFFICIAL_REPO_NAME: &str = "Nacho Official";
pub(crate) const OFFICIAL_REPO_OWNER: &str = "Ola Hulleberg";
pub(crate) const OFFICIAL_REPO_URL: &str = "https://repo.nachoapp.dev";
pub(crate) const LEGACY_OFFICIAL_REPO_URLS: [&str; 2] = [
    "https://nacho-plugins.ola-hulleberg.workers.dev",
    "https://nachoapp.dev",
];
pub(crate) const OFFICIAL_PUBLIC_KEY: &str =
    "1b24f9fd88abab3632a782a8ab034cc4106cdb441680d4464c6509d301154067";
