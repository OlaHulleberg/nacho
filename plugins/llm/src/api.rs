use nacho_contracts::llm::CompleteReq;
use serde_json::Value;

use crate::codec;
use crate::fault::Fault;
use crate::mock;
use crate::openai;
use crate::transport::Transport;

pub async fn handle<T: Transport + Sync>(
    transport: &T,
    method: &str,
    body: &[u8],
) -> Result<Value, Fault> {
    match method {
        "complete" => complete(transport, codec::decode(body)?).await,
        other => Err(Fault::new(
            "unknown_method",
            format!("unsupported method llm.{other}"),
        )),
    }
}

async fn complete<T: Transport + Sync>(
    transport: &T,
    request: CompleteReq,
) -> Result<Value, Fault> {
    let response = match request.config.provider.as_str() {
        "openai-compatible" => openai::complete(transport, &request).await?,
        "mock" => mock::complete(&request),
        other => {
            return Err(Fault::new(
                "unknown_provider",
                format!("unsupported provider {other}"),
            ));
        }
    };
    codec::encode(&response)
}