use nacho_contracts::acp_remote::{AcpHostEndpoint, AcpProxyTurnReq};
use nacho_contracts::agent::ExternalTurnReq;
use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::api::append_url_path;
use crate::grant::Grant;
use crate::host::{Host, HostError, call_json};
use crate::manifest::{MCP_TOKENS_NAMESPACE, NAMESPACE};
use crate::store;
use crate::stream::{self, SseTurnOutcome};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub operation_id: String,
    turn_id: u64,
    resource: String,
    generation: u64,
    lease: Option<u64>,
    owner_epoch: u64,
    phase: String,
    result_ref: Option<String>,
}

fn interrupted() -> HostError {
    HostError::new(
        "external_turn_interrupted",
        "External operation unavailable or interrupted",
    )
}

async fn compare_put<H: Host>(
    host: &H,
    key: &str,
    expected: Value,
    value: Value,
) -> Result<bool, HostError> {
    call_json(
        host,
        services::STORAGE,
        "kv_compare_put",
        &json!({"namespace": NAMESPACE,"key":key,"expected":expected,"value":value}),
    )
    .await
}

async fn deployment<H: Host>(host: &H, grant: &Grant) -> Result<String, HostError> {
    if let Some(id) = &grant.deployment_id {
        return Ok(format!("pool-{id}"));
    }
    let key = "local_deployment";
    if let Some(id) = store::get(host, NAMESPACE, key).await? {
        return Ok(id);
    }
    let id = stream::random_bytes_32().ok_or_else(interrupted)?;
    let id = format!("local-{}", hex_lower(Sha256::digest(id)));
    if compare_put(host, key, Value::Null, json!(id)).await? {
        return Ok(id);
    }
    store::get(host, NAMESPACE, key)
        .await?
        .ok_or_else(interrupted)
}

fn identity(deployment: &str, session: &str, turn: u64) -> String {
    let key = json!([deployment, session, turn]).to_string();
    hex_lower(Sha256::digest(key.as_bytes()))
}

pub(crate) async fn active<H: Host>(host: &H, session_id: &str) -> bool {
    let key = format!("operation:{session_id}");
    store::get::<Value, _>(host, NAMESPACE, &key)
        .await
        .ok()
        .flatten()
        .and_then(|receipt| {
            receipt
                .get("phase")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .is_some_and(|phase| matches!(phase.as_str(), "dispatching" | "reattaching" | "running"))
}

pub(crate) async fn pending<H: Host>(
    host: &H,
    req: &ExternalTurnReq,
) -> Result<Receipt, HostError> {
    let key = format!("operation:{}", req.session_id);
    let old = store::get::<Receipt, _>(host, NAMESPACE, &key)
        .await?
        .filter(|r| r.turn_id == req.turn_id)
        .ok_or_else(interrupted)?;
    Ok(old)
}

pub(crate) async fn claim<H: Host>(
    host: &H,
    req: &ExternalTurnReq,
    grant: &Grant,
    pending: Option<Receipt>,
) -> Result<(Receipt, bool), HostError> {
    let key = format!("operation:{}", req.session_id);
    let resume = pending.is_some();
    let previous: Option<Receipt> = match pending {
        Some(old) => Some(old),
        None => store::get(host, NAMESPACE, &key).await?,
    };
    let deployment = deployment(host, grant).await?;
    let id = identity(&deployment, &req.session_id, req.turn_id);
    let ticket = grant.ticket.as_ref().unwrap_or(&Value::Null);
    let resource = ticket["vm"].as_str().unwrap_or(&grant.endpoint.host_id);
    let attach = resume || previous.as_ref().is_some_and(|r| r.turn_id == req.turn_id);
    let receipt = if attach {
        let Some(mut old) = previous.clone().filter(|r| r.turn_id == req.turn_id) else {
            return Err(interrupted());
        };
        if old.operation_id != id || old.resource != resource {
            old.finish(host, &req.session_id, false).await;
            old.release(host).await;
            return Err(interrupted());
        }
        old.owner_epoch += 1;
        old.lease = ticket["operation_id"].as_u64();
        old.generation = ticket["generation"].as_u64().unwrap_or(0);
        old.phase = "reattaching".to_owned();
        old
    } else {
        Receipt {
            operation_id: id,
            turn_id: req.turn_id,
            resource: resource.to_owned(),
            generation: ticket["generation"].as_u64().unwrap_or(0),
            lease: ticket["operation_id"].as_u64(),
            owner_epoch: 1,
            phase: "dispatching".to_owned(),
            result_ref: None,
        }
    };
    let stale_previous = previous
        .as_ref()
        .is_some_and(|old| old.turn_id > receipt.turn_id);
    if !stale_previous {
        store::put(host, NAMESPACE, &key, &receipt).await?;
    }
    if let Some(old) = previous {
        if !attach {
            old.revoke(host).await;
        }
        old.release(host).await;
    }
    Ok((receipt, attach))
}

impl Receipt {
    pub async fn revoke<H: Host>(&self, host: &H) {
        let prefix = format!("nmcp_{}_", self.operation_id);
        if let Ok(tokens) = store::list::<String, _>(host, MCP_TOKENS_NAMESPACE, &prefix).await {
            for (key, _) in tokens {
                let _ = store::delete(host, MCP_TOKENS_NAMESPACE, &key).await;
            }
        }
    }

    pub async fn release<H: Host>(&self, host: &H) {
        if let Some(id) = self.lease {
            crate::grant::release(
                host,
                Some(json!({"vm":self.resource,"generation":self.generation,"operation_id":id})),
            )
            .await;
        }
    }

    pub async fn finish<H: Host>(&self, host: &H, session: &str, success: bool) {
        let key = format!("operation:{session}");
        let mut done = self.clone();
        done.lease = None;
        done.phase = if success { "completed" } else { "failed" }.to_owned();
        done.result_ref = success.then(|| format!("/v1/operations/{}", self.operation_id));
        let current = store::get::<Receipt, _>(host, NAMESPACE, &key)
            .await
            .ok()
            .flatten();
        let owns_key = current.as_ref().is_none_or(|stored| {
            stored.operation_id == self.operation_id
                && stored.turn_id == self.turn_id
                && stored.owner_epoch <= self.owner_epoch
        });
        if owns_key {
            let expected = current.map_or(Value::Null, |stored| json!(stored));
            let _ = compare_put(host, &key, expected, json!(done)).await;
        }
        self.revoke(host).await;
    }

    pub async fn recover<H: Host>(
        &self,
        host: &H,
        endpoint: &AcpHostEndpoint,
        req: &AcpProxyTurnReq,
    ) -> Result<SseTurnOutcome, HostError> {
        let path = format!("/v1/operations/{}", self.operation_id);
        let lookup = HttpRequest {
            method: "GET".to_owned(),
            url: append_url_path(&endpoint.endpoint_url, &path),
            headers: endpoint.headers.clone(),
            body: None,
            timeout_ms: Some(15000),
        };
        let resp: HttpResponse = call_json(host, services::HTTP, "request", &lookup).await?;
        if resp.status != 200 {
            return Err(interrupted());
        }
        let state: Value = serde_json::from_str(&resp.body).map_err(|_| interrupted())?;
        if state["operation_id"] != self.operation_id {
            return Err(interrupted());
        }
        let body = match state["phase"].as_str() {
            Some("running") => {
                crate::api::proxy_stream(
                    host,
                    endpoint,
                    &req.session_id,
                    &format!("{path}/stream"),
                    None,
                )
                .await?
            }
            Some("terminal") => format!("data: {}\n\n", state["receipt"]),
            _ => return Err(interrupted()),
        };
        crate::api::parse_turn(host, endpoint, req, &body).await
    }
}

fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
