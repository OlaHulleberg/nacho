use super::*;
use futures_util::{StreamExt, stream};
use nacho_kernel::dispatch::{DEFAULT_MAX_IN_FLIGHT, DEFAULT_STANDARD_TIMEOUT};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const RENDER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct RawParallelCall {
    service: String,
    method: String,
    #[serde(default)]
    input: Option<Box<RawValue>>,
}

impl KernelControlPlugin {
    pub(super) async fn call_parallel(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let mut calls: Vec<RawParallelCall> = input.parse_json()?;
        if calls.is_empty() {
            return Ok(Payload {
                content_type: Payload::JSON.to_owned(),
                body: b"[]".to_vec(),
            });
        }
        if calls.len() == 1 {
            let call = calls.pop().ok_or_else(|| KernelError::plugin("parallel", "empty"))?;
            let result = self.forward_with_timeout(caller, call).await;
            return Payload::json(&[result]);
        }
        let mut results: Vec<Result<Box<RawValue>, String>> =
            vec![Err("call timed out".to_owned()); calls.len()];
        let start = Instant::now();
        let deadline = start + DEFAULT_STANDARD_TIMEOUT;
        let render_deadline = start + RENDER_TIMEOUT;
        let mut pending = stream::iter(calls.into_iter().enumerate())
            .map(|(index, call)| async move {
                let result = if call.method == "render_ui" {
                    timeout_at(render_deadline, self.forward(caller, call))
                        .await
                        .unwrap_or_else(|_| Err("render_ui timed out".to_owned()))
                } else {
                    self.forward(caller, call).await
                };
                (index, result)
            })
            .buffer_unordered(DEFAULT_MAX_IN_FLIGHT);
        while let Ok(Some((index, result))) = timeout_at(deadline, pending.next()).await {
            results[index] = result;
        }
        Payload::json(&results)
    }

    async fn forward_with_timeout(
        &self,
        caller: &Caller,
        call: RawParallelCall,
    ) -> Result<Box<RawValue>, String> {
        let limit = if call.method == "render_ui" {
            RENDER_TIMEOUT
        } else {
            DEFAULT_STANDARD_TIMEOUT
        };
        timeout_at(Instant::now() + limit, self.forward(caller, call))
            .await
            .unwrap_or_else(|_| Err("call timed out".to_owned()))
    }

    async fn forward(
        &self,
        caller: &Caller,
        call: RawParallelCall,
    ) -> Result<Box<RawValue>, String> {
        if call.service == services::KERNEL_CONTROL {
            return Err("cannot nest kernel control calls".into());
        }
        let body = match call.input {
            Some(raw) => raw.get().as_bytes().to_vec(),
            None => b"null".to_vec(),
        };
        let input = Payload {
            content_type: Payload::JSON.to_owned(),
            body,
        };
        let payload = self
            .kernel
            .forward_service(caller, &call.service, &call.method, input)
            .await
            .map_err(|err| err.to_string())?;
        if payload.body.is_empty() {
            return RawValue::from_string("null".to_owned()).map_err(|err| err.to_string());
        }
        String::from_utf8(payload.body)
            .map_err(|err| err.to_string())
            .and_then(|text| RawValue::from_string(text).map_err(|err| err.to_string()))
    }
}
