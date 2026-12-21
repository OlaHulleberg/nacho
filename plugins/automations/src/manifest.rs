use nacho_contracts::{services, topics};

pub(crate) const ID: &str = "nacho.automations";
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const PROVIDES: [&str; 1] = [services::AUTOMATIONS];
pub(crate) const REQUIRES: [&str; 4] = [
    services::STORAGE,
    services::TOOLS,
    services::TIMER,
    services::CODEMODE,
];
pub(crate) const TICK_TOPIC: &str = "automations.tick";
pub(crate) const TICK_TIMER_ID: &str = "automations:tick";
pub(crate) const MAX_OUTPUT_CHARS: usize = 4_000;
pub(crate) const UI_TOPIC: &str = topics::AUTOMATIONS_UPDATED;
