use std::collections::{BTreeMap, HashMap};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::browser_auth::{
    AwaitLoopbackReq, AwaitLoopbackRes, CancelLoopbackReq, OpenUrlReq, OpenUrlRes,
    StartLoopbackReq, StartLoopbackRes,
};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

const PLUGIN_ID: &str = "nacho.host.browser-auth";
const VERSION: &str = "0.1.0";
const DEFAULT_TIMEOUT_MS: u64 = 180_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const CALLBACK_HTML: &str = "<!doctype html><html><head><meta charset=\"utf-8\">\
<title>Signed in</title><style>\
body{margin:0;height:100vh;display:flex;align-items:center;justify-content:center;\
background:#09090b;color:#f4f5f7;font:15px/1.5 -apple-system,BlinkMacSystemFont,sans-serif}\
.card{background:#111217;border:1px solid #22242b;border-radius:12px;padding:24px 32px;text-align:center}\
p{color:#9498a4;margin:6px 0 0;font-size:13px}\
</style></head><body><div class=\"card\"><strong>Authentication complete</strong>\
<p>You can close this tab and return to Nacho.</p></div></body></html>";

struct PendingCallback {
    rx: oneshot::Receiver<BTreeMap<String, String>>,
    task: JoinHandle<()>,
}

pub struct LocalBrowserAuthPlugin {
    pending: Arc<Mutex<HashMap<String, PendingCallback>>>,
    next_id: AtomicU64,
}

impl LocalBrowserAuthPlugin {
    pub fn new() -> Self {
        Self {
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
        }
    }

    fn open_url(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: OpenUrlReq = input.parse_json()?;
        let url = validate_browser_url(&req.url)?;
        launch_system_browser(&url)?;
        Payload::json(&OpenUrlRes { opened: true })
    }

    async fn start_loopback(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: StartLoopbackReq = if input.body.is_empty() {
            StartLoopbackReq::default()
        } else {
            input.parse_json()?
        };
        let path = normalize_callback_path(req.path.as_deref());
        let bind_addr = format!("127.0.0.1:{}", req.port.unwrap_or(0));
        let listener = TcpListener::bind(&bind_addr)
            .await
            .map_err(|err| KernelError::plugin("loopback_bind", err.to_string()))?;
        let port = listener
            .local_addr()
            .map_err(|err| KernelError::plugin("loopback_addr", err.to_string()))?
            .port();
        let redirect_uri = format!("http://127.0.0.1:{port}{path}");
        let callback_id = format!("cb-{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        let expected_path = path.clone();
        let task = tokio::spawn(async move {
            serve_single_callback(listener, &expected_path, tx).await;
        });
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(callback_id.clone(), PendingCallback { rx, task });
        Payload::json(&StartLoopbackRes {
            callback_id,
            redirect_uri,
        })
    }

    async fn await_loopback(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: AwaitLoopbackReq = input.parse_json()?;
        let entry = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&req.callback_id)
            .ok_or_else(|| {
                KernelError::plugin("unknown_callback", "loopback callback not found")
            })?;
        let timeout_ms = req
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .clamp(500, MAX_TIMEOUT_MS);
        let outcome = tokio::time::timeout(Duration::from_millis(timeout_ms), entry.rx).await;
        entry.task.abort();
        match outcome {
            Ok(Ok(params)) => Payload::json(&AwaitLoopbackRes { params }),
            Ok(Err(_)) => Err(KernelError::plugin(
                "callback_cancelled",
                "authentication callback ended before completion",
            )),
            Err(_) => Err(KernelError::plugin(
                "callback_timeout",
                "timed out waiting for browser authentication callback",
            )),
        }
    }

    fn cancel_loopback(&self, input: Payload) -> Result<Payload, KernelError> {
        let req: CancelLoopbackReq = input.parse_json()?;
        if let Some(entry) = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&req.callback_id)
        {
            entry.task.abort();
        }
        Payload::json(&serde_json::json!({ "cancelled": true }))
    }
}

impl Default for LocalBrowserAuthPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalBrowserAuthPlugin {
    fn icon(&self) -> Option<&'static str> {
        Some(include_str!("icons/browser_auth.svg"))
    }

    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: vec![services::BROWSER_AUTH.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::BROWSER_AUTH)?;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            if service != services::BROWSER_AUTH {
                return Err(KernelError::plugin(
                    "unknown_service",
                    format!("unsupported service {service}"),
                ));
            }
            match method {
                "open_url" => self.open_url(input),
                "start_loopback_callback" => self.start_loopback(input).await,
                "await_loopback_callback" => self.await_loopback(input).await,
                "cancel_loopback_callback" => self.cancel_loopback(input),
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unsupported method browser_auth.{other}"),
                )),
            }
        })
    }
}

fn validate_browser_url(raw: &str) -> Result<String, KernelError> {
    let url = raw.trim();
    if url.is_empty() || url.chars().any(char::is_control) {
        return Err(KernelError::plugin("invalid_url", "URL is empty or invalid"));
    }
    if url.starts_with("https://")
        || url.starts_with("http://127.0.0.1")
        || url.starts_with("http://localhost")
    {
        return Ok(url.to_owned());
    }
    Err(KernelError::plugin(
        "invalid_url",
        "only https:// or local loopback http:// URLs may be opened in the browser",
    ))
}

fn normalize_callback_path(raw: Option<&str>) -> String {
    let trimmed = raw.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("/callback");
    if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn launch_system_browser(url: &str) -> Result<(), KernelError> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(url);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", url]);
        c
    };
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(url);
        c
    };
    cmd.spawn()
        .map_err(|err| KernelError::plugin("browser_open", format!("failed to open browser: {err}")))?;
    Ok(())
}

async fn serve_single_callback(
    listener: TcpListener,
    expected_path: &str,
    tx: oneshot::Sender<BTreeMap<String, String>>,
) {
    let mut tx_opt = Some(tx);
    while let Ok((mut stream, _)) = listener.accept().await {
        let mut buf = vec![0u8; 8192];
        let Ok(n) = stream.read(&mut buf).await else {
            continue;
        };
        let req_text = String::from_utf8_lossy(&buf[..n]);
        let Some(target) = parse_request_target(&req_text) else {
            let _ = write_http_response(&mut stream, "400 Bad Request", "Bad Request").await;
            continue;
        };
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if path != expected_path {
            let _ = write_http_response(&mut stream, "404 Not Found", "Not Found").await;
            continue;
        }
        let params = parse_query_params(query);
        let _ = write_http_response(&mut stream, "200 OK", CALLBACK_HTML).await;
        if let Some(sender) = tx_opt.take() {
            let _ = sender.send(params);
        }
        break;
    }
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    body: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

fn parse_request_target(req: &str) -> Option<&str> {
    let first = req.lines().next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?;
    if method != "GET" {
        return None;
    }
    parts.next()
}

fn parse_query_params(query: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k), percent_decode(v));
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'+' {
            out.push(b' ');
            idx += 1;
        } else if bytes[idx] == b'%'
            && idx + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[idx + 1]), hex_val(bytes[idx + 2]))
        {
            out.push((hi << 4) | lo);
            idx += 3;
        } else {
            out.push(bytes[idx]);
            idx += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(ch: u8) -> Option<u8> {
    match ch {
        b'0'..=b'9' => Some(ch - b'0'),
        b'a'..=b'f' => Some(ch - b'a' + 10),
        b'A'..=b'F' => Some(ch - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_allowed_browser_url_schemes() {
        assert!(validate_browser_url("https://example.com/auth").is_ok());
        assert!(validate_browser_url("http://127.0.0.1:8080/cb").is_ok());
        assert!(validate_browser_url("http://localhost:3000/cb").is_ok());
        assert!(validate_browser_url("file:///etc/passwd").is_err());
        assert!(validate_browser_url("javascript:alert(1)").is_err());
        assert!(validate_browser_url("http://evil.example.com").is_err());
    }

    #[tokio::test]
    async fn loopback_callback_captures_oauth_query_params() {
        let plugin = LocalBrowserAuthPlugin::new();
        let started: StartLoopbackRes = plugin
            .start_loopback(Payload::empty())
            .await
            .expect("start")
            .parse_json()
            .expect("parse");
        let url = format!("{}?code=abc%20123&state=xyz", started.redirect_uri);
        let client = reqwest::Client::new();
        let req_task = tokio::spawn(async move { client.get(&url).send().await });
        let awaited: AwaitLoopbackRes = plugin
            .await_loopback(
                Payload::json(&AwaitLoopbackReq {
                    callback_id: started.callback_id,
                    timeout_ms: Some(5_000),
                })
                .expect("json"),
            )
            .await
            .expect("await")
            .parse_json()
            .expect("res");
        let resp = req_task.await.expect("join").expect("http");
        assert_eq!(resp.status().as_u16(), 200);
        assert_eq!(awaited.params.get("code").map(String::as_str), Some("abc 123"));
        assert_eq!(awaited.params.get("state").map(String::as_str), Some("xyz"));
    }
}
