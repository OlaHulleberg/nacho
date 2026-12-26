mod http;
mod pairing;
pub use pairing::Health;
#[cfg(test)]
mod tests;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub origin: String,
    pub token: String,
}

#[derive(Clone)]
pub struct Client {
    origin: Url,
    http: reqwest::Client,
}

#[derive(Debug)]
pub enum Error {
    DeviceUnauthorized,
    Http(u16),
    Message(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DeviceUnauthorized => "Device access expired or revoked. Pair this phone again.",
            Self::Http(status) => {
                return write!(f, "Nacho Cloud rejected the request (HTTP {status}).");
            }
            Self::Message(message) => message,
        })
    }
}

impl std::error::Error for Error {}

type Result<T> = std::result::Result<T, Error>;

const INVALID_RESPONSE: Error = Error::Message("Invalid response from Nacho Cloud.");

impl Client {
    pub fn new(credentials: Credentials) -> Result<Self> {
        Ok(Self {
            origin: http::origin(&credentials.origin)?,
            http: http::transport(Some(&credentials.token))?,
        })
    }
}
