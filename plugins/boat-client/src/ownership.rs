use crate::{
    Connection,
    host::{Host, HostError},
    http::{BoatCall, DEFAULT_BOAT_TIMEOUT_MS, map_http_error, send_raw},
    journal::{Journal, State},
    lease::{SandboxRecord, now_epoch_ms, parse_sandbox_record, sleep_ms},
    pagination,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub struct ResumeBoundReq<'a> {
    pub id: &'a str,
    pub machine: &'a str,
    pub ttl_secs: u64,
}

pub struct Scope {
    labels: Value,
    stream: String,
}

pub fn digest(bytes: impl AsRef<[u8]>) -> String {
    hex_lower(Sha256::digest(bytes))
}

pub(crate) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn mismatch() -> HostError {
    HostError::new(
        "boat_ownership",
        "Boat VM identity or ownership does not match this binding",
    )
}

pub(crate) fn matches_scope(row: &Value, cfg: &Connection, labels: &Value) -> bool {
    let Some(expected) = labels.as_object() else {
        return false;
    };
    let actual = &row["labels"];
    org_matches(row, cfg)
        && !expected.is_empty()
        && expected
            .iter()
            .all(|(key, val)| actual.get(key) == Some(val))
}

fn org_matches(row: &Value, cfg: &Connection) -> bool {
    let Some(pin) = cfg.org.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    let reported = row
        .get("orgId")
        .or_else(|| row.get("organizationId"))
        .or_else(|| row.get("org"))
        .or_else(|| row.get("organization"));
    match reported {
        Some(org) => org.as_str().or_else(|| org["id"].as_str()) == Some(pin),
        None => row["labels"]["nacho_org"] == pin,
    }
}

fn verified(
    val: &Value,
    cfg: &Connection,
    labels: &Value,
    id: &str,
) -> Result<SandboxRecord, HostError> {
    let row = val.get("sandbox").unwrap_or(val);
    if !matches_scope(row, cfg, labels) {
        return Err(mismatch());
    }
    checked_record(val, labels, id)
}

fn checked_record(val: &Value, labels: &Value, id: &str) -> Result<SandboxRecord, HostError> {
    let row = val.get("sandbox").unwrap_or(val);
    if !valid_id(id) || row["id"] != id || val["ok"] == false {
        return Err(mismatch());
    }
    let mut record = parse_sandbox_record(val);
    record.labels = labels.clone();
    if record.state.is_empty() {
        return Err(mismatch());
    }
    Ok(record)
}

async fn read_sandbox<H: Host>(
    host: &H,
    cfg: &Connection,
    id: &str,
) -> Result<Option<Value>, HostError> {
    if !valid_id(id) {
        return Err(mismatch());
    }
    let resp = send_raw(
        host,
        cfg,
        BoatCall {
            method: "GET",
            path: &format!("/sandboxes/{id}"),
            body: None,
            idem_key: None,
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        },
    )
    .await?;
    if resp.status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&resp.status) {
        return Err(map_http_error(resp.status, &resp.body));
    }
    serde_json::from_str(&resp.body)
        .map(Some)
        .map_err(|_| mismatch())
}

pub(crate) async fn get_verified<H: Host>(
    host: &H,
    cfg: &Connection,
    labels: &Value,
    id: &str,
) -> Result<Option<SandboxRecord>, HostError> {
    read_sandbox(host, cfg, id)
        .await?
        .map(|val| verified(&val, cfg, labels, id))
        .transpose()
}

impl Scope {
    pub(crate) fn tag_restore(&mut self, name: &str) {
        self.labels["nacho_restored_from"] = Value::String(name.into());
    }

    pub fn labels(&self) -> &Value {
        &self.labels
    }

    pub async fn new<H: Host>(
        host: &H,
        cfg: &Connection,
        session: Option<&str>,
    ) -> Result<Self, HostError> {
        let deployment = cfg.deployment(host).await?;
        let account = cfg
            .org
            .as_deref()
            .map(str::trim)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("key-{}", digest(cfg.api_key.trim())));
        if cfg.api_key.trim().is_empty()
            || account.is_empty()
            || session.is_some_and(|s| s.trim().is_empty())
        {
            return Err(mismatch());
        }
        let role = if session.is_some() {
            "workspace"
        } else {
            "acp-proxy"
        };
        let mut labels = json!({
            "nacho_managed":"true",
            "nacho_org":account,
            "nacho_deployment":deployment,
            "nacho_role":role,
            "nacho_generation":cfg.generation.to_string()
        });
        if let Some(id) = session {
            labels["nacho_session"] = Value::String(digest(id));
        }
        let claim = digest(json!([account, deployment, role, cfg.generation, session]).to_string());
        labels["nacho_claim"] = Value::String(claim.clone());
        Ok(Self {
            labels,
            stream: format!("boat:claim:{claim}"),
        })
    }

    pub async fn discard<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        id: &str,
    ) -> Result<(), HostError> {
        let mut journal = Journal::default();
        journal.refresh(host, &self.stream).await?;
        if !matches!(&journal.state, State::Bound(vm) if vm==id) {
            return Err(mismatch());
        }
        if let Some(record) = self.verify_binding(host, cfg, &mut journal, id).await?
            && !crate::lease::is_stopping_state(&record.state)
        {
            return Err(mismatch());
        }
        if !journal
            .compare_exchange(host, &self.stream, State::Discarding(id.into()))
            .await?
        {
            return Err(mismatch());
        }
        self.finish_discard(host, cfg, &mut journal, id).await
    }

    async fn finish_discard(
        &self,
        host: &impl Host,
        cfg: &Connection,
        journal: &mut Journal,
        id: &str,
    ) -> Result<(), HostError> {
        if let Some(record) = get_verified(host, cfg, &self.labels, id).await? {
            if !crate::lease::is_stopping_state(&record.state) {
                if !journal
                    .compare_exchange(host, &self.stream, State::Bound(id.into()))
                    .await?
                {
                    return Err(mismatch());
                }
                return Err(HostError::new(
                    "boat_discard_aborted",
                    "VM left stopping state before discard",
                ));
            }
            let response = crate::http::send_with_confirmation(
                host,
                cfg,
                BoatCall {
                    method: "DELETE",
                    path: &format!("/sandboxes/{id}"),
                    body: None,
                    idem_key: None,
                    timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
                },
                Some(id),
            )
            .await?;
            if !(200..300).contains(&response.status) && response.status != 404 {
                return Err(map_http_error(response.status, &response.body));
            }
        }
        if !journal
            .compare_exchange(host, &self.stream, State::Vacant)
            .await?
        {
            return Err(mismatch());
        }
        Ok(())
    }

    pub async fn inspect<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        id: &str,
    ) -> Result<Option<SandboxRecord>, HostError> {
        let mut journal = Journal::default();
        journal.refresh(host, &self.stream).await?;
        if matches!(journal.state, State::Bound(_)) {
            return self.verify_binding(host, cfg, &mut journal, id).await;
        }
        match pagination::find(host, cfg, &self.labels).await? {
            Some(found) if found == id => get_verified(host, cfg, &self.labels, id).await,
            None => self.verify_binding(host, cfg, &mut journal, id).await,
            _ => Err(mismatch()),
        }
    }

    pub async fn resume_bound<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        req: &ResumeBoundReq<'_>,
    ) -> Result<Option<SandboxRecord>, HostError> {
        let id = req.id;
        if !valid_id(id) {
            return Err(mismatch());
        }
        let mut journal = Journal::default();
        journal.refresh(host, &self.stream).await?;
        if !matches!(&journal.state, State::Bound(bound) if bound == id) {
            return Ok(None);
        }
        let resp = send_raw(
            host,
            cfg,
            BoatCall {
                method: "POST",
                path: &format!("/sandboxes/{id}/resume"),
                body: Some(json!({"type": req.machine, "ttlSeconds": req.ttl_secs.max(1)})),
                idem_key: None,
                timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
            },
        )
        .await?;
        if resp.status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&resp.status) {
            return Err(map_http_error(resp.status, &resp.body));
        }
        let val: Value = serde_json::from_str(&resp.body).unwrap_or_default();
        self.verify_resume_response(host, cfg, id, &val).await
    }

    async fn verify_resume_response<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        id: &str,
        val: &Value,
    ) -> Result<Option<SandboxRecord>, HostError> {
        let row = val.get("sandbox").unwrap_or(val);
        if row.get("id").is_some_and(|other| other != id) {
            return Err(mismatch());
        }
        if row.get("labels").is_some_and(Value::is_object) {
            return verified(val, cfg, &self.labels, id).map(Some);
        }
        let Some(mut bound) = get_verified(host, cfg, &self.labels, id).await? else {
            return Ok(None);
        };
        let parsed = parse_sandbox_record(val);
        if !parsed.state.is_empty() {
            bound.state = parsed.state;
        }
        if parsed.archive_after.is_some() {
            bound.archive_after = parsed.archive_after;
            bound.archive_after_ms = parsed.archive_after_ms;
        }
        if parsed.ttl_seconds.is_some() {
            bound.ttl_seconds = parsed.ttl_seconds;
        }
        Ok(Some(bound))
    }

    async fn verify_binding<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        journal: &mut Journal,
        id: &str,
    ) -> Result<Option<SandboxRecord>, HostError> {
        match &journal.state {
            State::Bound(bound) if bound == id => {}
            State::Vacant if self.labels["nacho_role"] == "acp-proxy" => {}
            _ => return Err(mismatch()),
        }
        let Some(record) = get_verified(host, cfg, &self.labels, id).await? else {
            return Ok(None);
        };
        if matches!(journal.state, State::Vacant)
            && !journal
                .compare_exchange(host, &self.stream, State::Bound(id.into()))
                .await?
            && !matches!(&journal.state, State::Bound(bound) if bound == id)
        {
            return Err(mismatch());
        }
        Ok(Some(record))
    }

    fn create_claim(&self, body: &Value, epoch: u64) -> State {
        let idempotency_key = if self.labels["nacho_role"] == "workspace" {
            digest(format!("{}:{epoch}:{}", self.stream, body["type"]))
        } else {
            digest(format!("{}:{epoch}", self.stream))
        };
        State::Creating {
            deadline_ms: now_epoch_ms().saturating_add(DEFAULT_BOAT_TIMEOUT_MS + 5_000),
            idempotency_key,
        }
    }

    pub async fn acquire<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        cached: Option<&str>,
        body: Value,
    ) -> Result<SandboxRecord, HostError> {
        let mut journal = Journal::default();
        loop {
            journal.refresh(host, &self.stream).await?;
            if let State::Discarding(id) = &journal.state {
                let id = id.clone();
                self.finish_discard(host, cfg, &mut journal, &id).await?;
                continue;
            }
            if let State::Creating { deadline_ms, .. } = &journal.state
                && now_epoch_ms() < *deadline_ms
            {
                sleep_ms(100).await;
                continue;
            }
            if let Some(id) = cached
                && matches!(journal.state, State::Bound(_))
                && let Some(rec) = self.verify_binding(host, cfg, &mut journal, id).await?
            {
                return Ok(rec);
            }
            let found = pagination::find(host, cfg, &self.labels).await?;
            if let Some(id) = found {
                if cached.is_some_and(|old| old != id) {
                    return Err(mismatch());
                }
                if let Some(record) = self.reconcile(host, cfg, &mut journal, id).await? {
                    return Ok(record);
                }
                continue;
            }
            if let Some(id) = cached {
                return self
                    .verify_binding(host, cfg, &mut journal, id)
                    .await?
                    .ok_or_else(mismatch);
            }
            if !matches!(journal.state, State::Vacant) {
                return Err(HostError::new(
                    "boat_unresolved",
                    "Cannot verify previous Boat VM or create outcome",
                ));
            }
            let pending = self.create_claim(&body, journal.epoch);
            if journal
                .compare_exchange(host, &self.stream, pending)
                .await?
            {
                return self.create(host, cfg, &mut journal, body).await;
            }
        }
    }

    async fn reconcile<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        journal: &mut Journal,
        id: String,
    ) -> Result<Option<SandboxRecord>, HostError> {
        if matches!(&journal.state, State::Bound(old) if old != &id) {
            return Err(mismatch());
        }
        let record = get_verified(host, cfg, &self.labels, &id)
            .await?
            .ok_or_else(mismatch)?;
        if matches!(journal.state, State::Bound(_))
            || journal
                .compare_exchange(host, &self.stream, State::Bound(id))
                .await?
        {
            return Ok(Some(record));
        }
        Ok(None)
    }

    async fn created_record<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        resp: nacho_contracts::http::HttpResponse,
    ) -> Result<SandboxRecord, HostError> {
        if !(200..300).contains(&resp.status) {
            let mut error = map_http_error(resp.status, &resp.body);
            if matches!(resp.status, 400 | 403 | 422) {
                error.code = "boat_create_rejected".into();
            }
            return Err(error);
        }
        let val: Value = serde_json::from_str(&resp.body).map_err(|_| mismatch())?;
        let row = val.get("sandbox").unwrap_or(&val);
        let id = row["id"].as_str().ok_or_else(mismatch)?;
        if row.get("labels").is_none() || row.get("state").is_none() {
            return get_verified(host, cfg, &self.labels, id)
                .await?
                .ok_or_else(mismatch);
        }
        verified(&val, cfg, &self.labels, id)
    }

    async fn create<H: Host>(
        &self,
        host: &H,
        cfg: &Connection,
        journal: &mut Journal,
        mut body: Value,
    ) -> Result<SandboxRecord, HostError> {
        let State::Creating {
            idempotency_key: key,
            deadline_ms,
        } = &journal.state
        else {
            return Err(mismatch());
        };
        if now_epoch_ms() >= *deadline_ms {
            return Err(mismatch());
        }
        body["labels"] = self.labels.clone();
        let call = BoatCall {
            method: "POST",
            path: "/sandboxes",
            body: Some(body),
            idem_key: Some(key),
            timeout_ms: Some(DEFAULT_BOAT_TIMEOUT_MS),
        };
        let response = send_raw(host, cfg, call).await;
        let rejected = matches!(&response, Ok(resp) if matches!(resp.status, 400 | 401 | 402 | 403 | 422 | 429));
        let result = match response {
            Ok(resp) => self.created_record(host, cfg, resp).await,
            Err(err) => Err(err),
        };
        let next = match &result {
            Ok(record) => State::Bound(record.id.clone()),
            Err(_) if rejected => State::Vacant,
            Err(_) => State::Uncertain,
        };
        if !journal.compare_exchange(host, &self.stream, next).await? {
            return Err(mismatch());
        }
        result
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{HostFuture, block_on};

    fn config() -> Connection {
        Connection {
            api_key: "fixture".into(),
            org: Some("alpha".into()),
            deployment_id: Some("deployment".into()),
            ..Default::default()
        }
    }

    #[test]
    fn all_scoped_fields_and_reported_identity_are_required() -> Result<(), HostError> {
        let cfg = config();
        let scope = block_on(Scope::new(&Fake, &cfg, None))?;
        let mut row = json!({"id":"vm1","state":"ready","orgId":"alpha","labels":scope.labels()});
        assert!(verified(&row, &cfg, scope.labels(), "vm1").is_ok());
        assert!(verified(&row, &cfg, scope.labels(), "vm2").is_err());
        for (key, _) in scope.labels().as_object().into_iter().flatten() {
            let mut foreign = row.clone();
            foreign["labels"][key] = json!("different");
            assert!(verified(&foreign, &cfg, scope.labels(), "vm1").is_err());
        }
        row["orgId"] = json!("beta");
        assert!(verified(&row, &cfg, scope.labels(), "vm1").is_err());
        Ok(())
    }

    #[test]
    fn replacement_uses_new_idempotency_key() -> Result<(), HostError> {
        let scope = block_on(Scope::new(&Fake, &config(), Some("s")))?;
        let key = |epoch| match scope.create_claim(&json!({"type":"small"}), epoch) {
            State::Creating {
                idempotency_key, ..
            } => idempotency_key,
            _ => String::new(),
        };
        assert_eq!(key(1), key(1));
        assert_ne!(key(1), key(4));
        Ok(())
    }

    struct Fake;

    impl Host for Fake {
        fn call<'a>(
            &'a self,
            _: &'a str,
            _: &'a str,
            _: Value,
        ) -> HostFuture<'a, Result<Value, HostError>> {
            Box::pin(async { Err(mismatch()) })
        }
        fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
            Box::pin(async { Err(mismatch()) })
        }
    }
}
