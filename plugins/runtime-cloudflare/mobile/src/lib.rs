mod http;
mod pairing;
#[cfg(test)]
mod tests;

use nacho_contracts::ui::{UiActionReq, UiActionRes, UiClientContext, UiSnapshot, UiUpdateRes};
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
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
    Message(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DeviceUnauthorized => "Device access expired or revoked. Pair this phone again.",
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

    fn ui_request(
        &self,
        method: Method,
        path: &str,
        client: &UiClientContext,
    ) -> Result<reqwest::RequestBuilder> {
        let header =
            serde_json::to_string(client).map_err(|_| Error::Message("Invalid UI context."))?;
        if header.len() > 512 || !header.is_ascii() {
            return Err(Error::Message("Invalid UI context."));
        }
        Ok(self
            .endpoint(method, path)
            .header("x-nacho-ui-client", header))
    }

    pub async fn get_ui_snapshot(&self, client: &UiClientContext) -> Result<UiSnapshot> {
        let snapshot = http::json(
            self.ui_request(Method::GET, "/ui/device", client)?,
            http::Operation::Refresh,
        )
        .await?;
        check_snapshot(&snapshot)?;
        Ok(snapshot)
    }

    pub async fn get_ui_update(
        &self,
        since: Option<u64>,
        client: &UiClientContext,
    ) -> Result<UiUpdateRes> {
        let mut request = self.ui_request(Method::GET, "/ui/device/update", client)?;
        if let Some(version) = since {
            request = request.query(&[("since", version)]);
        }
        let update = http::json(request, http::Operation::Refresh).await?;
        if let UiUpdateRes::Snapshot { snapshot } = &update {
            check_snapshot(snapshot)?;
        }
        Ok(update)
    }

    pub async fn dispatch_ui_action(
        &self,
        req: &UiActionReq,
        client: &UiClientContext,
    ) -> Result<UiActionRes> {
        let request = self
            .ui_request(Method::POST, "/ui/device/action", client)?
            .json(req);
        http::json(request, http::Operation::Action).await
    }
}

fn check_snapshot(snapshot: &UiSnapshot) -> Result<()> {
    snapshot.root.as_ref().map(|_| ()).ok_or(INVALID_RESPONSE)
}
