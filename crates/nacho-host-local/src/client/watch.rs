use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;
use tokio::time::{interval, sleep};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{Connector, connect_async_tls_with_config};

use super::{NachoClient, send_json};

#[derive(Clone, Copy)]
pub struct WatchOptions {
    pub retry: Duration,
    pub max_retry: Duration,
    pub poll: Duration,
    pub poll_immediately: bool,
}

pub enum WatchEvent<'a> {
    Connected,
    Frame(&'a Message),
    Retry,
    Poll,
}

fn tls_connector() -> Option<Connector> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(Connector::Rustls(Arc::new(config)))
}

impl NachoClient {
    async fn socket_url(&self, ws_url: &str) -> Option<Url> {
        #[derive(serde::Deserialize)]
        struct Ticket {
            ticket: String,
        }

        let mut url = Url::parse(ws_url).ok()?;
        let ticket_url = super::http::http_url(ws_url)?.join("auth/ws-ticket").ok()?;
        if let Some(token) = self.token_for(ticket_url.as_str()) {
            let request = self.http.post(ticket_url).bearer_auth(token);
            let response: Ticket = send_json(request).await.ok()?;
            url.query_pairs_mut().append_pair("ticket", &response.ticket);
        }
        Some(url)
    }

    pub async fn watch(
        &self,
        ws_url: Option<&str>,
        options: WatchOptions,
        notify: impl Fn(WatchEvent),
    ) {
        let Some(url) = ws_url else {
            let mut ticks = interval(options.poll);
            if !options.poll_immediately {
                ticks.tick().await;
            }
            loop {
                ticks.tick().await;
                notify(WatchEvent::Poll);
            }
        };
        let tls = if url.starts_with("wss:") {
            let Ok(Some(connector)) = tokio::task::spawn_blocking(tls_connector).await else {
                return;
            };
            connector
        } else {
            Connector::Plain
        };
        let mut delay = options.retry;
        loop {
            if let Some(target) = self.socket_url(url).await
                && let Ok((mut socket, _)) =
                    connect_async_tls_with_config(target.as_str(), None, false, Some(tls.clone()))
                        .await
            {
                delay = options.retry;
                notify(WatchEvent::Connected);
                while let Some(Ok(frame)) = socket.next().await {
                    notify(WatchEvent::Frame(&frame));
                    if frame.is_close() {
                        break;
                    }
                }
            }
            sleep(delay).await;
            notify(WatchEvent::Retry);
            delay = delay.saturating_mul(2).min(options.max_retry);
        }
    }
}
