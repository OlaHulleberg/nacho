use std::future::Future;
use std::pin::Pin;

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

pub(crate) trait Host: Sync {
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

enum JoinSlot<F: Future> {
    Pending(Pin<Box<F>>),
    Ready(F::Output),
    Taken,
}

struct JoinAll<F: Future> {
    slots: Vec<JoinSlot<F>>,
}

impl<F: Future> Unpin for JoinAll<F> {}

impl<F: Future> Future for JoinAll<F> {
    type Output = Vec<F::Output>;

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        let mut all_ready = true;
        for slot in &mut self.slots {
            if let JoinSlot::Pending(fut) = slot {
                match fut.as_mut().poll(cx) {
                    std::task::Poll::Ready(val) => *slot = JoinSlot::Ready(val),
                    std::task::Poll::Pending => all_ready = false,
                }
            }
        }
        if !all_ready {
            return std::task::Poll::Pending;
        }
        let mut out = Vec::with_capacity(self.slots.len());
        for slot in &mut self.slots {
            if let JoinSlot::Ready(val) = std::mem::replace(slot, JoinSlot::Taken) {
                out.push(val);
            }
        }
        std::task::Poll::Ready(out)
    }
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

pub(crate) async fn join_all<F: Future>(futures: Vec<F>) -> Vec<F::Output> {
    JoinAll {
        slots: futures
            .into_iter()
            .map(|f| JoinSlot::Pending(Box::pin(f)))
            .collect(),
    }
    .await
}

#[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
pub(crate) fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}