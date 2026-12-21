use super::transport::Events;
use super::*;
use futures_util::SinkExt;
use reqwest::header::{HeaderName, HeaderValue};
use std::sync::OnceLock;
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_tungstenite::tungstenite::{Error, Message, client::IntoClientRequest};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const PING_INTERVAL: Duration = Duration::from_secs(25);
const PONG_TIMEOUT: Duration = Duration::from_secs(15);

fn build_tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|err| err.to_string())
    .map(|builder| Arc::new(builder.with_root_certificates(roots).with_no_client_auth()))
}

fn connector() -> Result<Connector, KernelError> {
    static TLS: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    match TLS.get_or_init(build_tls_config) {
        Ok(config) => Ok(Connector::Rustls(Arc::clone(config))),
        Err(err) => Err(KernelError::plugin("http", err.clone())),
    }
}

pub(super) async fn run(events: &Events, req: &HttpWatchReq) -> Result<Value, KernelError> {
    let mut request = req.url.as_str().into_client_request().map_err(header_err)?;
    for (name, value) in &req.headers {
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(header_err)?;
        let value = HeaderValue::from_str(value).map_err(header_err)?;
        request.headers_mut().insert(name, value);
    }
    let tls = if request.uri().scheme_str() == Some("wss") {
        tokio::task::spawn_blocking(connector)
            .await
            .map_err(header_err)??
    } else {
        Connector::Plain
    };
    let connect = connect_async_tls_with_config(request, None, false, Some(tls));
    match timeout(DEFAULT_CONNECT_TIMEOUT, connect)
        .await
        .map_err(header_err)?
    {
        Ok((socket, response)) => {
            events
                .emit("open", json!({"status":response.status().as_u16()}))
                .await;
            receive(events, socket).await
        }
        Err(Error::Http(response)) => {
            let status = response.status().as_u16();
            Ok(json!({"status":status,"error":format!("HTTP {status}")}))
        }
        Err(err) => Err(header_err(err)),
    }
}

async fn receive(events: &Events, mut socket: Socket) -> Result<Value, KernelError> {
    let mut next_ping = Instant::now() + PING_INTERVAL;
    let mut deadline = None;
    loop {
        let frame = tokio::select! {
            biased;
            _ = sleep_until(deadline.unwrap_or(next_ping)) => {
                if deadline.is_some() {
                    return Ok(json!({"reason":"timeout","error":"WebSocket heartbeat timed out"}));
                }
                timeout(PONG_TIMEOUT, socket.send(Message::Ping(Default::default())))
                    .await.map_err(header_err)?.map_err(header_err)?;
                next_ping = Instant::now() + PING_INTERVAL;
                deadline = Some(Instant::now() + PONG_TIMEOUT);
                continue;
            }
            frame = socket.next() => frame,
        };
        deadline = None;
        match frame.transpose().map_err(header_err)? {
            Some(Message::Text(text)) => {
                events.emit("message", json!({"data":text.as_str()})).await
            }
            Some(Message::Binary(bytes)) => {
                events.emit("message", json!({"data":base64::engine::general_purpose::STANDARD.encode(bytes),"encoding":"base64"})).await;
            }
            Some(Message::Close(close)) => {
                let _ = timeout(PONG_TIMEOUT, socket.flush()).await;
                return Ok(match close {
                    Some(frame) => {
                        json!({"code":u16::from(frame.code),"reason":frame.reason.as_str()})
                    }
                    None => json!({}),
                });
            }
            Some(Message::Ping(_)) => {
                timeout(PONG_TIMEOUT, socket.flush())
                    .await
                    .map_err(header_err)?
                    .map_err(header_err)?;
            }
            None => return Ok(json!({})),
            _ => {}
        }
    }
}

#[test]
fn tls_connector_builds_with_an_explicit_crypto_provider() {
    assert!(matches!(connector(), Ok(Connector::Rustls(_))));
}
