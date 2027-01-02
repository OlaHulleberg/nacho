use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::Url;
use tokio::time::{interval, sleep};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::client::Request;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderValue};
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
    async fn socket_request(&self, ws_url: &str) -> Option<Request> {
        let url = Url::parse(ws_url).ok()?;
        let http_url = super::http::http_url(ws_url)?;
        if url.path().ends_with("/ui/ws") {
            let mut request = url.as_str().into_client_request().ok()?;
            if let Some(token) = self.token_for(http_url.as_str()) {
                let mut bearer = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
                bearer.set_sensitive(true);
                request.headers_mut().insert(AUTHORIZATION, bearer);
            }
            return Some(request);
        }
        let target = self.local_socket_url(url, http_url).await?;
        target.as_str().into_client_request().ok()
    }

    async fn local_socket_url(&self, mut url: Url, http_url: Url) -> Option<Url> {
        #[derive(serde::Deserialize)]
        struct Ticket {
            ticket: String,
        }

        let ticket_url = http_url.join("auth/ws-ticket").ok()?;
        if let Some(token) = self.token_for(ticket_url.as_str()) {
            let request = self.http.post(ticket_url).bearer_auth(token);
            let response: Ticket = send_json(request).await.ok()?;
            url.query_pairs_mut()
                .append_pair("ticket", &response.ticket);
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
            if let Some(request) = self.socket_request(url).await
                && let Ok((mut socket, _)) =
                    connect_async_tls_with_config(request, None, false, Some(tls.clone())).await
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

#[cfg(test)]
mod tests {
    use futures_util::SinkExt as _;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio_tungstenite::accept_hdr_async;
    use tokio_tungstenite::tungstenite::handshake::server::Request;

    use super::{AUTHORIZATION, Duration, Message, NachoClient, WatchEvent, WatchOptions, sleep};
    use crate::client::EndpointKind;

    const UPDATE: &str = r#"{"type":"ui_update","update":{"kind":"unchanged","version":7}}"#;

    async fn push_update(listener: TcpListener) {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_hdr_async(stream, |request: &Request, response| {
            assert_eq!(request.uri(), "/ui/ws");
            assert_eq!(request.headers()[AUTHORIZATION], "Bearer ndev_test_token");
            Ok(response)
        })
        .await
        .unwrap();
        socket.send(Message::text(UPDATE)).await.unwrap();
    }

    #[tokio::test]
    async fn watch_authenticates_ui_upgrade_and_delivers_push() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = EndpointKind::RemoteHttp {
            base_url: format!("http://{}", listener.local_addr().unwrap()),
            session_id: String::new(),
        };
        let client = NachoClient::new().with_bearer_token(&endpoint, "ndev_test_token".to_owned());
        let url = endpoint.ws_url().unwrap();
        let options = WatchOptions {
            retry: Duration::from_secs(1),
            max_retry: Duration::from_secs(2),
            poll: Duration::from_secs(3),
            poll_immediately: false,
        };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let watch = client.watch(Some(&url), options, |event| match event {
            WatchEvent::Connected => tx.send("connected".to_owned()).unwrap(),
            WatchEvent::Frame(Message::Text(text)) => tx.send(text.to_string()).unwrap(),
            _ => {}
        });
        tokio::select! {
            () = watch => panic!("watch ended before receiving the update"),
            () = sleep(Duration::from_secs(5)) => panic!("timed out waiting for UI push"),
            () = async {
                push_update(listener).await;
                assert_eq!(rx.recv().await.as_deref(), Some("connected"));
                assert_eq!(rx.recv().await.as_deref(), Some(UPDATE));
            } => {}
        }
    }
}
