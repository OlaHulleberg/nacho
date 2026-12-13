use super::*;
use futures_util::{StreamExt, stream};
use nacho_contracts::protocol::ParallelCall;
use nacho_kernel::dispatch::{DEFAULT_MAX_IN_FLIGHT, DEFAULT_STANDARD_TIMEOUT};
use serde_json::Value;

impl KernelControlPlugin {
    pub(super) async fn call_parallel(
        &self,
        caller: &Caller,
        input: Payload,
    ) -> Result<Payload, KernelError> {
        let calls: Vec<ParallelCall> = input.parse_json()?;
        let mut results = vec![Err("call timed out".to_owned()); calls.len()];
        let deadline = tokio::time::Instant::now() + DEFAULT_STANDARD_TIMEOUT;
        let mut pending = stream::iter(calls.into_iter().enumerate())
            .map(|(index, call)| async move { (index, self.forward(caller, call).await) })
            .buffer_unordered(DEFAULT_MAX_IN_FLIGHT);
        while let Ok(Some((index, result))) =
            tokio::time::timeout_at(deadline, pending.next()).await
        {
            results[index] = result;
        }
        Payload::json(&results)
    }

    async fn forward(&self, caller: &Caller, call: ParallelCall) -> Result<Value, String> {
        if call.service == services::KERNEL_CONTROL {
            return Err("cannot nest kernel control calls".into());
        }
        let input = Payload::json(&call.input).map_err(|err| err.to_string())?;
        self.kernel
            .forward_service(caller, &call.service, &call.method, input)
            .await
            .and_then(|payload| payload.parse_json())
            .map_err(|err| err.to_string())
    }
}
