use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.runtime.cloudflare";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const SERVICE: &str = "service.runtime.cloudflare";
pub(crate) const RUNTIME_ID: &str = "cloudflare";
pub(crate) const PROVIDES: [&str; 1] = [SERVICE];
pub(crate) const REQUIRES: [&str; 3] = [services::STORAGE, services::RUNTIMES, services::HTTP];
pub(crate) const NAMESPACE: &str = "runtime_cf";
pub(crate) const PENDING_CONFIG_KEY: &str = "pending_config";
pub(crate) const CONFIG_KEY: &str = "config";
pub(crate) const INVENTORY_KEY: &str = "inventory";
pub(crate) const UPDATE_UI_KEY: &str = "update_ui";
pub(crate) const LOCAL: &str = "local";
pub(crate) const UI_SHELL_SERVICE: &str = "service.ui.shell";
pub(crate) const SIDEBAR_FOOTER_SLOT: &str = "sidebar_footer";
pub(crate) const SIDEBAR_FOOTER_COMPACT_SLOT: &str = "sidebar_footer_compact";
pub(crate) const SIDEBAR_UPDATES_ID: &str = "nacho.runtime.cloudflare.sidebar-updates";
pub(crate) const SIDEBAR_UPDATES_COMPACT_ID: &str =
    "nacho.runtime.cloudflare.sidebar-updates-compact";
pub(crate) const CLEAR_UPDATE_NOTICE_TOPIC: &str = "runtime_cloudflare.clear_update_notice";
#[allow(dead_code)]
pub(crate) const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#F38020" d="M16.51 17.63l.64-2.2c.29-1 .18-1.92-.3-2.59-.44-.61-1.18-.97-2.07-1.01l-10.7-.14a.18.18 0 01-.15-.08.2.2 0 01-.02-.17.26.26 0 01.22-.18l10.8-.14c1.28-.06 2.67-1.1 3.15-2.37l.62-1.61a.42.42 0 00.02-.25A7.01 7.01 0 005.28 7.5a3.16 3.16 0 00-2.23-.61A3.18 3.18 0 00.28 9.65c-.04.26-.04.52-.01.77A4.52 4.52 0 000 18h16.25a.32.32 0 00.26-.37z"/><path fill="#FAAE40" d="M19.56 10.67c-.1 0-.2 0-.3.01a.2.2 0 00-.18.14l-.42 1.46c-.29 1-.18 1.92.3 2.59.44.61 1.18.97 2.07 1.01l1.79.11c.06 0 .12.04.15.09.04.06.04.13.02.19a.26.26 0 01-.22.18l-1.87.11c-1.29.06-2.68 1.1-3.16 2.37l-.14.36c-.03.09.03.18.12.18h6.16a.21.21 0 00.2-.15 4.46 4.46 0 00-4.52-5.56z"/></svg>"##;