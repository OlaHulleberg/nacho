use nacho_contracts::services;

pub(crate) const ID: &str = "nacho.decisions";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::DECISIONS];
pub(crate) const REQUIRES: [&str; 2] = [services::STORAGE, services::TOOLS];
#[allow(dead_code)]
pub(crate) const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="currentColor" d="M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20Zm0 4a1.5 1.5 0 1 1 0 3 1.5 1.5 0 0 1 0-3Zm1 12h-2v-1h-1v-2h1v-3h-1v-2h3v5h1v2h-1Z"/></svg>"##;
