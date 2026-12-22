use serde::{Deserialize, Serialize};

pub const MAX_BYTES: usize = 1_048_576;

pub fn valid_session(session: &str) -> bool {
    (1..=160).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_:".contains(&b))
}

pub fn valid_event(event: &str) -> bool {
    (1..=80).contains(&event.len())
        && event
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_' || b.is_ascii_digit())
}

pub fn valid_delivery(delivery: &str) -> bool {
    (1..=100).contains(&delivery.len())
        && delivery
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub fn valid_id(id: &str) -> bool {
    id.strip_prefix("listener-")
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

#[derive(Deserialize, Serialize)]
pub struct Request {
    pub session: String,
    pub id: String,
    pub event: String,
    pub delivery: String,
    pub body: String,
}
