use super::*;
use futures_util::{StreamExt, stream};
use nacho_contracts::protocol::ParallelCall;
use nacho_kernel::dispatch::{DEFAULT_MAX_IN_FLIGHT, DEFAULT_STANDARD_TIMEOUT};
use serde_json::value::RawValue;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const RENDER_TIMEOUT: Duration = Duration::from_secs(5);

impl KernelControlPlugin {
    pub(super) async fn call_parallel(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let calls: Vec<ParallelCall> = input.parse_json()?;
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

    async fn forward(&self, caller: &Caller, call: ParallelCall) -> Result<Box<RawValue>, String> {
        if call.service == services::KERNEL_CONTROL {
            return Err("cannot nest kernel control calls".into());
        }
        let input = Payload::json(&call.input).map_err(|err| err.to_string())?;
        let payload = self
            .kernel
            .forward_service(caller, &call.service, &call.method, input)
            .await
            .map_err(|err| err.to_string())?;
        if payload.body.is_empty() {
            return RawValue::from_string("null".to_owned()).map_err(|err| err.to_string());
        }
        serde_json::from_slice(&payload.body).map_err(|err| err.to_string())
    }
}
