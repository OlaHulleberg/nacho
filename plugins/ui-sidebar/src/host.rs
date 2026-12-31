use std::future::Future;
use std::pin::Pin;

use nacho_contracts::session::{ListSessionsRes, SessionMeta};
use nacho_contracts::ui::UiNode;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

#[derive(Debug, Clone)]
pub(crate) struct HostError {
    pub code: String,
    pub message: String,
}

impl HostError {
    pub(crate) fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn now_ms() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or_default()
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn now_ms() -> u64 {
    0
}

pub(crate) trait Host: Sync {
    fn now_ms(&self) -> u64 {
        now_ms()
    }

    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>>;

    fn call_bytes<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<Vec<u8>, HostError>> {
        Box::pin(async move {
            let value = if input.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&input)
                    .map_err(|error| HostError::new("deserialize", error.to_string()))?
            };
            let output = self.call(service, method, value).await?;
            serde_json::to_vec(&output)
                .map_err(|error| HostError::new("serialize", error.to_string()))
        })
    }

    fn call_slot<'a>(
        &'a self,
        input: Vec<u8>,
    ) -> HostFuture<'a, Result<Vec<UiNode>, HostError>> {
        Box::pin(async move {
            #[derive(serde::Deserialize)]
            struct SlotRes {
                #[serde(default)]
                nodes: Vec<UiNode>,
            }
            let bytes = self
                .call_bytes("service.ui.shell", "render_slot", input)
                .await?;
            if bytes.is_empty() {
                return Ok(Vec::new());
            }
            let parsed: SlotRes = serde_json::from_slice(&bytes)
                .map_err(|error| HostError::new("deserialize", error.to_string()))?;
            Ok(parsed.nodes)
        })
    }

    fn call_list_sessions<'a>(&'a self) -> HostFuture<'a, Result<Vec<SessionMeta>, HostError>> {
        Box::pin(async move {
            let bytes = self
                .call_bytes(
                    nacho_contracts::services::SESSION,
                    "list_sessions",
                    b"null".to_vec(),
                )
                .await?;
            if bytes.is_empty() {
                return Ok(Vec::new());
            }
            let parsed: ListSessionsRes = serde_json::from_slice(&bytes)
                .map_err(|error| HostError::new("deserialize", error.to_string()))?;
            Ok(parsed.sessions)
        })
    }

    fn emit<'a>(&'a self, topic: &'a str, data: Value) -> HostFuture<'a, Result<(), HostError>>;
}

pub(crate) async fn call_json<H, Req, Res>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<Res, HostError>
where
    H: Host,
    Req: Serialize,
    Res: DeserializeOwned,
{
    let input = serde_json::to_vec(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let bytes = host.call_bytes(service, method, input).await?;
    if bytes.is_empty() {
        serde_json::from_value(Value::Null)
            .map_err(|error| HostError::new("deserialize", error.to_string()))
    } else {
        serde_json::from_slice(&bytes)
            .map_err(|error| HostError::new("deserialize", error.to_string()))
    }
}

pub(crate) async fn call_void<H, Req>(
    host: &H,
    service: &str,
    method: &str,
    request: &Req,
) -> Result<(), HostError>
where
    H: Host,
    Req: Serialize,
{
    let input = serde_json::to_vec(request)
        .map_err(|error| HostError::new("serialize", error.to_string()))?;
    let _ = host.call_bytes(service, method, input).await?;
    Ok(())
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Value, HostError> {
    serde_json::to_value(value).map_err(|error| HostError::new("serialize", error.to_string()))
}

pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> Result<T, HostError> {
    serde_json::from_value(value).map_err(|error| HostError::new("deserialize", error.to_string()))
}

struct Join2<A: Future, B: Future> {
    a: Option<Pin<Box<A>>>,
    b: Option<Pin<Box<B>>>,
    out_a: Option<A::Output>,
    out_b: Option<B::Output>,
}

impl<A: Future, B: Future> Unpin for Join2<A, B> {}

impl<A: Future, B: Future> Future for Join2<A, B> {
    type Output = (A::Output, B::Output);

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        if let Some(fut) = self.a.as_mut()
            && let std::task::Poll::Ready(val) = fut.as_mut().poll(cx)
        {
            self.out_a = Some(val);
            self.a = None;
        }
        if let Some(fut) = self.b.as_mut()
            && let std::task::Poll::Ready(val) = fut.as_mut().poll(cx)
        {
            self.out_b = Some(val);
            self.b = None;
        }
        if self.out_a.is_some()
            && self.out_b.is_some()
            && let (Some(a), Some(b)) = (self.out_a.take(), self.out_b.take())
        {
            return std::task::Poll::Ready((a, b));
        }
        std::task::Poll::Pending
    }
}

pub(crate) async fn join2<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    Join2 {
        a: Some(Box::pin(a)),
        b: Some(Box::pin(b)),
        out_a: None,
        out_b: None,
    }
    .await
}
