use std::collections::BTreeMap;

use nacho_contracts::{http, services};
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use worker::{Fetch, Headers, Method, Request, RequestInit};

const PLUGIN_ID: &str = "nacho.cf.http";
const VERSION: &str = "0.1.0";

#[derive(Default)]
pub struct CfHttpPlugin;

fn request_failure(error: worker::Error) -> KernelError {
    KernelError::plugin("http", error.to_string())
}

fn parse_method(value: &str) -> Result<Method, KernelError> {
    Method::all()
        .into_iter()
        .find(|candidate| candidate.as_ref().eq_ignore_ascii_case(value))
        .ok_or_else(|| KernelError::plugin("http_method", format!("unsupported method: {value}")))
}

fn build_headers(map: &BTreeMap<String, String>) -> Result<Headers, KernelError> {
    let headers = Headers::new();
    for (name, value) in map {
        headers.set(name, value).map_err(request_failure)?;
    }
    Ok(headers)
}

fn collect_headers(headers: &Headers) -> BTreeMap<String, String> {
    headers.entries().collect()
}

impl CfHttpPlugin {
    async fn request(&self, req: http::HttpRequest) -> Result<http::HttpResponse, KernelError> {
        let mut init = RequestInit::new();
        init.with_method(parse_method(&req.method)?);
        init.with_headers(build_headers(&req.headers)?);
        if let Some(body) = req.body {
            init.with_body(Some(body.into()));
        }
        let request = Request::new_with_init(&req.url, &init).map_err(request_failure)?;
        let mut response = Fetch::Request(request)
            .send()
            .await
            .map_err(request_failure)?;
        let status = response.status_code();
        let headers = collect_headers(response.headers());
        let body = response.text().await.map_err(request_failure)?;
        Ok(http::HttpResponse {
            status,
            headers,
            body,
        })
    }
}

async fn dispatch(
    plugin: &CfHttpPlugin,
    method: &str,
    input: Payload,
) -> Result<Payload, KernelError> {
    match method {
        "request" => {
            let response = plugin.request(input.parse_json()?).await?;
            Payload::json(&response)
        }
        other => Err(KernelError::plugin("unknown_method", other)),
    }
}

impl PluginInstance for CfHttpPlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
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
            ctx.provide_service(services::HTTP)?;
            tracing::debug!(plugin = PLUGIN_ID, "mounted");
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _service: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(dispatch(self, method, input))
    }
}