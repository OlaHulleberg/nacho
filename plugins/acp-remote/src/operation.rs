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
use crate::route::TurnRoute;
use crate::store;
use crate::stream::{self, SseTurnOutcome};

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Receipt {
    pub operation_id: String,
    turn_id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    route: Option<TurnRoute>,
    resource: String,
    generation: u64,
    lease: Option<u64>,
    owner_epoch: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    continuation_epoch: Option<u64>,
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

async fn install_owner(
    host: &impl Host,
    key: &str,
    previous: Option<&Receipt>,
    next: &Receipt,
) -> Result<(), HostError> {
    if previous.is_some_and(|old| old.turn_id > next.turn_id)
        || !compare_put(host, key, json!(previous), json!(next)).await?
    {
        return Err(HostError::new(
            "operation_superseded",
            "Another stream already owns this operation",
        ));
    }
    Ok(())
}

fn continuation_identity(deployment: &str, session: &str, turn: u64, epoch: u64) -> String {
    let key = json!([deployment, session, turn, "recovery", epoch]).to_string();
    hex_lower(Sha256::digest(key.as_bytes()))
}

pub(crate) async fn claim_continuation<H: Host>(
    host: &H,
    req: &AcpProxyTurnReq,
    grant: &Grant,
    previous: &Receipt,
) -> Result<Receipt, HostError> {
    let key = format!("operation:{}", req.session_id);
    let deployment = deployment(host, grant).await?;
    let next_epoch = previous.owner_epoch.saturating_add(1);
    let id = continuation_identity(&deployment, &req.session_id, req.turn_id, next_epoch);
    let ticket = grant.ticket.as_ref().unwrap_or(&Value::Null);
    let resource = ticket["vm"].as_str().unwrap_or(&grant.endpoint.host_id);
    let receipt = Receipt {
        operation_id: id,
        route: TurnRoute::new(grant),
        turn_id: req.turn_id,
        resource: resource.to_owned(),
        generation: ticket["generation"].as_u64().unwrap_or(0),
        lease: ticket["operation_id"].as_u64(),
        owner_epoch: next_epoch,
        continuation_epoch: Some(next_epoch),
        phase: "dispatching".to_owned(),
        result_ref: None,
    };
    install_owner(host, &key, Some(previous), &receipt).await?;
    previous.revoke(host).await;
    if !previous.same_lease(&receipt) {
        previous.release(host).await;
    }
    Ok(receipt)
}

fn identity(deployment: &str, session: &str, turn: u64) -> String {
    let key = json!([deployment, session, turn]).to_string();
    hex_lower(Sha256::digest(key.as_bytes()))
}

fn active_phase(phase: &str) -> bool {
    matches!(phase, "dispatching" | "reattaching" | "running")
}

#[derive(Deserialize)]
pub(crate) struct ActiveTurn {
    pub turn_id: u64,
    phase: String,
    route: Option<TurnRoute>,
}

impl ActiveTurn {
    pub fn endpoint(self) -> Option<AcpHostEndpoint> {
        self.route?.endpoint()
    }
}

pub(crate) async fn active_turn<H: Host>(host: &H, session_id: &str) -> Option<ActiveTurn> {
    let key = format!("operation:{session_id}");
    store::get::<ActiveTurn, _>(host, NAMESPACE, &key)
        .await
        .ok()?
        .filter(|turn| active_phase(&turn.phase))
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
    if let Some(receipt) = pending.as_ref().filter(|r| r.is_paused()) {
        return Ok((receipt.clone(), true));
    }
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
        if !old.matches_claim(&deployment, &req.session_id, resource) {
            old.finish(host, &req.session_id, false).await;
            old.release(host).await;
            return Err(interrupted());
        }
        old.owner_epoch += 1;
        old.route = TurnRoute::new(grant);
        old.lease = ticket["operation_id"].as_u64();
        old.generation = ticket["generation"].as_u64().unwrap_or(0);
        old.phase = "reattaching".to_owned();
        old
    } else {
        Receipt {
            operation_id: id,
            route: TurnRoute::new(grant),
            turn_id: req.turn_id,
            resource: resource.to_owned(),
            generation: ticket["generation"].as_u64().unwrap_or(0),
            lease: ticket["operation_id"].as_u64(),
            owner_epoch: 1,
            continuation_epoch: None,
            phase: "dispatching".to_owned(),
            result_ref: None,
        }
    };
    install_owner(host, &key, previous.as_ref(), &receipt).await?;
    if let Some(old) = previous {
        if !attach {
            old.revoke(host).await;
        }
        old.release(host).await;
    }
    Ok((receipt, attach))
}

impl Receipt {
    pub fn refresh_route(&self, grant: &Grant) {
        if let Some(route) = &self.route {
            route.refresh(grant);
        }
    }

    fn same_lease(&self, other: &Self) -> bool {
        self.lease == other.lease
            && self.resource == other.resource
            && self.generation == other.generation
    }

    fn matches_claim(&self, deployment: &str, session: &str, resource: &str) -> bool {
        let expected_id = match self.continuation_epoch {
            Some(epoch) => continuation_identity(deployment, session, self.turn_id, epoch),
            None => identity(deployment, session, self.turn_id),
        };
        self.operation_id == expected_id && self.resource == resource
    }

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

    pub fn is_paused(&self) -> bool {
        self.phase == "paused_for_update"
    }

    pub async fn finish_paused(&self, host: &impl Host, session: &str) {
        self.finish_as(host, session, "paused_for_update").await;
    }

    pub async fn finish<H: Host>(&self, host: &H, session: &str, success: bool) {
        self.finish_as(host, session, if success { "completed" } else { "failed" })
            .await;
    }

    async fn finish_as(&self, host: &impl Host, session: &str, phase: &str) {
        let key = format!("operation:{session}");
        let mut done = self.clone();
        done.lease = None;
        done.route = None;
        done.phase = phase.to_owned();
        done.result_ref =
            (phase == "completed").then(|| format!("/v1/operations/{}", self.operation_id));
        if !matches!(
            compare_put(host, &key, json!(self), json!(done)).await,
            Ok(true)
        ) {
            let Ok(current) = store::get::<Receipt, _>(host, NAMESPACE, &key).await else {
                return;
            };
            if current.is_some_and(|owner| {
                owner.operation_id == self.operation_id && active_phase(&owner.phase)
            }) {
                return;
            }
        }
        self.revoke(host).await;
    }

    async fn fetch_operation_state<H: Host>(
        &self,
        host: &H,
        endpoint: &AcpHostEndpoint,
        path: &str,
    ) -> Result<Value, HostError> {
        let lookup = HttpRequest {
            method: "GET".to_owned(),
            url: append_url_path(&endpoint.endpoint_url, path),
            headers: endpoint.headers.clone(),
            body: None,
            timeout_ms: Some(15000),
        };
        let resp: HttpResponse = call_json(host, services::HTTP, "request", &lookup).await?;
        if matches!(resp.status, 404 | 410) {
            return Err(interrupted());
        }
        if resp.status != 200 {
            let snippet: String = resp.body.trim().chars().take(240).collect();
            return Err(HostError::new(
                "acp_proxy_http",
                format!("ACP proxy returned HTTP {}: {snippet}", resp.status),
            ));
        }
        let state: Value = serde_json::from_str(&resp.body).map_err(|_| interrupted())?;
        if state["operation_id"] != self.operation_id {
            return Err(interrupted());
        }
        Ok(state)
    }

    pub async fn recover<H: Host>(
        &self,
        host: &H,
        endpoint: &AcpHostEndpoint,
        req: &AcpProxyTurnReq,
    ) -> Result<SseTurnOutcome, HostError> {
        crate::api::set_turn_detail(
            host,
            &req.session_id,
            Some("Reconnecting to Cloud agent..."),
        )
        .await;
        let path = format!("/v1/operations/{}", self.operation_id);
        let state = self.fetch_operation_state(host, endpoint, &path).await?;
        let body = match state["phase"].as_str() {
            Some("running") => {
                match crate::api::proxy_stream(
                    host,
                    endpoint,
                    &req.session_id,
                    &format!("{path}/stream"),
                    None,
                )
                .await
                {
                    Ok(body) => body,
                    Err(err) if err.code != "acp_remote_turn" => {
                        let recheck = self.fetch_operation_state(host, endpoint, &path).await;
                        match recheck {
                            Ok(ref latest) if latest["phase"].as_str() == Some("terminal") => {
                                terminal_stream(latest)
                            }
                            _ => return Err(err),
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
            Some("terminal") => terminal_stream(&state),
            _ => return Err(interrupted()),
        };
        crate::api::parse_turn(host, endpoint, req, &body).await
    }
}

fn terminal_stream(state: &Value) -> String {
    use std::fmt::Write as _;
    let mut stream = String::new();
    for frame in state["frames"].as_array().into_iter().flatten() {
        let _ = writeln!(stream, "data: {frame}\n");
    }
    let _ = writeln!(stream, "data: {}\n", state["receipt"]);
    stream
}

pub(crate) fn hex_lower(bytes: impl AsRef<[u8]>) -> String {
    use std::fmt::Write as _;
    let bytes = bytes.as_ref();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
