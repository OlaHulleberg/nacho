use std::collections::BTreeMap;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};

const PLUGIN_ID: &str = "nacho.host.http-local";

pub struct LocalHttpPlugin {
    client: reqwest::Client,
}

impl LocalHttpPlugin {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }

    async fn request(&self, input: Payload) -> Result<Payload, KernelError> {
        let request: HttpRequest = input.parse_json()?;
        let method =
            reqwest::Method::from_bytes(request.method.as_bytes()).map_err(header_err)?;
        let mut builder = self.client.request(method, &request.url);
        for (name, value) in &request.headers {
            let name =
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(header_err)?;
            let value = reqwest::header::HeaderValue::from_str(value).map_err(header_err)?;
            builder = builder.header(name, value);
        }
        if let Some(body) = request.body {
            builder = builder.body(body);
        }
        let response = builder.send().await.map_err(http_err)?;
        let status = response.status().as_u16();
        let headers = collect_headers(response.headers());
        let body = response.text().await.map_err(http_err)?;
        Payload::json(&HttpResponse {
            status,
            headers,
            body,
        })
    }
}

impl Default for LocalHttpPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginInstance for LocalHttpPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::HTTP.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(
        &'a self,
        ctx: Context,
        _config: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            for service in self.describe().provides {
                ctx.provide_service(service)?;
            }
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
            if service != services::HTTP {
                return Err(KernelError::ServiceNotFound(service.to_owned()));
            }
            match method {
                "request" => self.request(input).await,
                other => Err(KernelError::plugin(
                    "unknown_method",
                    format!("unknown http method: {other}"),
                )),
            }
        })
    }
}

fn collect_headers(headers: &reqwest::header::HeaderMap) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect()
}

fn http_err(error: reqwest::Error) -> KernelError {
    KernelError::plugin("http", error.to_string())
}

fn header_err(error: impl std::fmt::Display) -> KernelError {
    KernelError::plugin("http", error.to_string())
}