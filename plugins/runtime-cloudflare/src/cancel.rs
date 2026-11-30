use nacho_contracts::services;
use nacho_contracts::tools::CancelTurnReq;
use serde_json::Value;

use crate::api::{load_config, post_json, worker_endpoint};
use crate::host::{Host, HostError};

pub(crate) async fn cancel_turn<H: Host>(
    host: &H,
    request: CancelTurnReq,
) -> Result<Value, HostError> {
    let config = load_config(host).await?;
    let action = format!("service/{}/cancel_turn", services::LOOP);
    let url = worker_endpoint(&config, &request.session_id, &action);
    post_json::<_, _, Value>(host, &config, &url, &request).await?;
    Ok(Value::Null)
}
