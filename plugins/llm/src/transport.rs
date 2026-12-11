use std::future::Future;

use nacho_contracts::http::{HttpRequest, HttpResponse, HttpStreamReq};
use nacho_contracts::services;
use nacho_sdk::PluginCtx;
use serde_json::Value;

use crate::fault::Fault;

#[cfg(target_arch = "wasm32")]
pub trait MaybeSend {}

#[cfg(target_arch = "wasm32")]
impl<T: ?Sized> MaybeSend for T {}

#[cfg(not(target_arch = "wasm32"))]
pub trait MaybeSend: Send {}

#[cfg(not(target_arch = "wasm32"))]
impl<T: Send + ?Sized> MaybeSend for T {}

pub trait Transport {
    fn request(
        &self,
        request: &HttpRequest,
    ) -> impl Future<Output = Result<HttpResponse, Fault>> + MaybeSend;

    fn call(
        &self,
        service: &str,
        method: &str,
        input: &Value,
    ) -> impl Future<Output = Result<Value, Fault>> + MaybeSend;

    fn request_stream(
        &self,
        request: &HttpStreamReq,
    ) -> impl Future<Output = Result<HttpResponse, Fault>> + MaybeSend
    where
        Self: Sync,
    {
        async move {
            let input = serde_json::to_value(request)?;
            match self.call(services::HTTP, "request_stream", &input).await {
                Ok(value) => Ok(serde_json::from_value(value)?),
                Err(error) if error.code == "unknown_method" => {
                    let plain = HttpRequest {
                        method: request.method.clone(),
                        url: request.url.clone(),
                        headers: request.headers.clone(),
                        body: request.body.clone(),
                        timeout_ms: None,
                    };
                    self.request(&plain).await
                }
                Err(error) => Err(error),
            }
        }
    }
}

pub struct GuestTransport {
    ctx: PluginCtx,
}

impl GuestTransport {
    pub fn new(ctx: PluginCtx) -> Self {
        Self { ctx }
    }
}

impl Transport for GuestTransport {
    async fn request(&self, request: &HttpRequest) -> Result<HttpResponse, Fault> {
        Ok(self.ctx.call_json(services::HTTP, "request", request)?)
    }

    async fn call(&self, service: &str, method: &str, input: &Value) -> Result<Value, Fault> {
        let value: Value = self.ctx.call_json(service, method, input)?;
        Ok(value)
    }
}