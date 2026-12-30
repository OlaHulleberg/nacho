use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::binding::{BindingRow, TargetUpdate};
use super::db::{Db, GitError, Result};

const INVOCATION_DOMAIN: &[u8] = b"nacho:git-invocation:v1:";
const HANDLE_DOMAIN: &[u8] = b"nacho:git-provider-handle:v1:";
const CAPABILITY_PREFIX: &str = "ngit1_";
const HANDLE_PREFIX: &str = "ngith1_";
const MAX_DEADLINE_MS: u64 = 15 * 60 * 1000;

fn default_scope_read() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub(crate) struct GitScopes {
    #[serde(default = "default_scope_read", rename = "scope_read")]
    pub read: bool,
    #[serde(default, rename = "scope_intent")]
    pub intent: bool,
}

#[derive(Debug, Clone)]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) struct InvocationRow {
    pub zone_id: String,
    pub invocation_id: String,
    pub kind: String,
    pub logical_session_id: String,
    pub root_session_id: String,
    pub workspace_session_id: String,
    pub binding_generation: u64,
    pub account: Option<(u64, u64)>,
    pub owner: String,
    pub repo: String,
    pub provider_id: String,
    pub provider_service: String,
    pub instance_id: String,
    pub instance_generation: u64,
    pub boot_id: Option<String>,
    pub turn_id: Option<String>,
    pub call_id: Option<String>,
    pub external: bool,
    pub scope: GitScopes,
    pub created_at_ms: u64,
    pub deadline_ms: u64,
    pub state: String,
}

pub(crate) struct PendingInvocation<'a> {
    pub session_id: &'a str,
    pub logical_session_id: &'a str,
    pub root_session_id: &'a str,
    pub workspace_session_id: &'a str,
    pub kind: &'a str,
    pub turn_id: Option<&'a str>,
    pub call_id: Option<&'a str>,
    pub external: bool,
    pub scope: GitScopes,
    pub deadline_ms: Option<u64>,
    pub now: i64,
}

pub(crate) struct RedeemTarget<'a> {
    pub provider_id: &'a str,
    pub provider_service: &'a str,
    pub instance_id: &'a str,
    pub instance_generation: u64,
    pub boot_id: Option<&'a str>,
}

pub(crate) fn canonical_hex32() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| GitError::new(500, "git_random", "Unable to mint Git capability."))?;
    let mut out = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

pub(crate) fn token_digest(domain: &[u8], token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(token.as_bytes());
    hex_lower(hasher.finalize())
}

pub(crate) fn handle_digest(handle: &str) -> String {
    token_digest(HANDLE_DOMAIN, handle)
}

pub(crate) fn capability_digest(capability: &str) -> String {
    token_digest(INVOCATION_DOMAIN, capability)
}

pub(crate) fn valid_capability_shape(capability: &str) -> bool {
    capability.len() == CAPABILITY_PREFIX.len() + 64
        && capability.starts_with(CAPABILITY_PREFIX)
        && capability[CAPABILITY_PREFIX.len()..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn valid_handle_shape(handle: &str) -> bool {
    handle.len() == HANDLE_PREFIX.len() + 64
        && handle.starts_with(HANDLE_PREFIX)
        && handle[HANDLE_PREFIX.len()..]
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn constant_time_equal(left: &str, right: &str) -> bool {
    left.len() == right.len() && bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

fn parse_invocation_row(row: &Value) -> Option<InvocationRow> {
    Some(InvocationRow {
        zone_id: row["zone_id"].as_str()?.into(),
        invocation_id: row["invocation_id"].as_str()?.to_owned(),
        kind: row["kind"].as_str()?.to_owned(),
        logical_session_id: row["logical_session_id"].as_str()?.to_owned(),
        root_session_id: row["root_session_id"].as_str()?.to_owned(),
        workspace_session_id: row["workspace_session_id"].as_str()?.to_owned(),
        binding_generation: row["binding_generation"].as_u64()?,
        account: row["credential_generation"]
            .as_u64()
            .zip(row["policy_revision"].as_u64()),
        owner: row["owner"].as_str()?.to_owned(),
        repo: row["repo"].as_str()?.to_owned(),
        provider_id: row["provider_id"].as_str().unwrap_or_default().to_owned(),
        provider_service: row["provider_service"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        instance_id: row["instance_id"].as_str().unwrap_or_default().to_owned(),
        instance_generation: row["instance_generation"].as_u64().unwrap_or_default(),
        boot_id: row["boot_id"].as_str().map(str::to_owned),
        turn_id: row["turn_id"].as_str().map(str::to_owned),
        call_id: row["call_id"].as_str().map(str::to_owned),
        external: row["external"] == 1,
        scope: GitScopes {
            read: row["scope_read"] == 1,
            intent: row["scope_intent"] == 1,
        },
        created_at_ms: row["created_at_ms"].as_u64()?,
        deadline_ms: row["deadline_ms"].as_u64()?,
        state: row["state"].as_str()?.to_owned(),
    })
}

impl Db {
    fn invocation_by(&self, column: &str, value: &str) -> Result<Option<InvocationRow>> {
        let query = format!("SELECT * FROM git_invocation WHERE {column}=? LIMIT 1");
        let row = self.rows(&query, vec![value.into()])?.pop();
        Ok(row.as_ref().and_then(parse_invocation_row))
    }
}
impl Db {
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn find_invocation(&self, handle_or_id: &str) -> Result<Option<InvocationRow>> {
        if valid_handle_shape(handle_or_id) {
            self.invocation_by("handle_digest", &handle_digest(handle_or_id))
        } else if valid_capability_shape(handle_or_id) {
            self.invocation_by("capability_digest", &capability_digest(handle_or_id))
        } else {
            self.invocation_by("invocation_id", handle_or_id)
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn pin_invocation_target(
        &self,
        invocation_id: &str,
        target: &RedeemTarget<'_>,
    ) -> Result<()> {
        self.exec(
            "UPDATE git_invocation SET provider_id=?, provider_service=?, instance_id=?, instance_generation=?, boot_id=? WHERE invocation_id=? AND state='pending'",
            vec![
                target.provider_id.into(),
                target.provider_service.into(),
                target.instance_id.into(),
                (target.instance_generation as i64).into(),
                target.boot_id.into(),
                invocation_id.into(),
            ],
        )
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn save_pending_intent(
        &self,
        invocation_id: &str,
        pending: &nacho_contracts::tools::PendingToolCall,
        now: i64,
    ) -> Result<()> {
        self.exec(
            "INSERT OR IGNORE INTO git_intent_pending(invocation_id,request_id,summary,detail,created_at_ms) VALUES(?,?,?,?,?)",
            vec![
                invocation_id.into(),
                pending.request_id.as_str().into(),
                pending.summary.as_str().into(),
                pending.detail.as_str().into(),
                now.into(),
            ],
        )
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn load_pending_intent(
        &self,
        invocation_id: &str,
    ) -> Result<Option<nacho_contracts::tools::PendingToolCall>> {
        let row = self
            .rows(
                "SELECT * FROM git_intent_pending WHERE invocation_id=? LIMIT 1",
                vec![invocation_id.into()],
            )?
            .pop();
        Ok(row.map(|value| nacho_contracts::tools::PendingToolCall {
            request_id: value["request_id"].as_str().unwrap_or_default().to_owned(),
            summary: value["summary"].as_str().unwrap_or_default().to_owned(),
            detail: value["detail"].as_str().unwrap_or_default().to_owned(),
        }))
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn load_finish_result(&self, invocation_id: &str) -> Result<Option<String>> {
        let row = self
            .rows(
                "SELECT response_json FROM git_finish_result WHERE invocation_id=? LIMIT 1",
                vec![invocation_id.into()],
            )?
            .pop();
        Ok(row.and_then(|value| value["response_json"].as_str().map(str::to_owned)))
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn save_finish_result(
        &self,
        invocation_id: &str,
        response: &str,
        now: i64,
    ) -> Result<()> {
        self.exec(
            "INSERT OR IGNORE INTO git_finish_result(invocation_id,response_json,created_at_ms) VALUES(?,?,?)",
            vec![invocation_id.into(), response.into(), now.into()],
        )
    }
}

impl Db {
    fn insert_pending_invocation(
        &self,
        req: PendingInvocation<'_>,
        binding_generation: u64,
        (owner, repo): (&str, &str),
        account: (u64, u64),
    ) -> Result<(String, InvocationRow)> {
        let zone = self.session_zone(req.logical_session_id)?;
        self.check_binding_zone(&zone, owner, repo)?;
        let invocation_id = format!("giti_{}", &canonical_hex32()?[..16]);
        let handle = format!("{HANDLE_PREFIX}{}", canonical_hex32()?);
        let deadline = req.deadline_ms.unwrap_or(300_000).clamp(1, MAX_DEADLINE_MS);
        self.exec(
            "INSERT INTO git_invocation(zone_id,invocation_id,handle_digest,kind,logical_session_id,root_session_id,workspace_session_id,binding_generation,owner,repo,turn_id,call_id,external,scope_read,scope_intent,deadline_ms,state,created_at_ms,credential_generation,policy_revision) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?, 'pending', ?,?,?)",
            vec![
                zone.as_str().into(),
                invocation_id.as_str().into(),
                handle_digest(&handle).into(),
                req.kind.into(),
                req.logical_session_id.into(),
                req.root_session_id.into(),
                req.workspace_session_id.into(),
                (binding_generation as i64).into(),
                owner.into(),
                repo.into(),
                req.turn_id.into(),
                req.call_id.into(),
                if req.external { 1i64 } else { 0i64 }.into(),
                if req.scope.read { 1i64 } else { 0i64 }.into(),
                if req.scope.intent { 1i64 } else { 0i64 }.into(),
                req.now.saturating_add(deadline as i64).into(),
                req.now.into(),(account.0 as i64).into(),(account.1 as i64).into(),
            ],
        )?;
        let row = self
            .invocation_by("invocation_id", &invocation_id)?
            .ok_or_else(|| {
                GitError::new(
                    500,
                    "git_invocation",
                    "Cloud Git invocation was not stored.",
                )
            })?;
        let _ = req.session_id;
        Ok((handle, row))
    }

    pub(crate) fn create_pending_invocation(
        &self,
        req: PendingInvocation<'_>,
        binding: &BindingRow,
    ) -> Result<(String, InvocationRow)> {
        self.insert_pending_invocation(
            req,
            binding.binding_generation,
            (&binding.owner, &binding.repo),
            (binding.credential_generation, binding.policy_revision),
        )
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn create_unbound_invocation(
        &self,
        req: PendingInvocation<'_>,
        account: (u64, u64),
    ) -> Result<(String, InvocationRow)> {
        self.insert_pending_invocation(req, 0, ("", ""), account)
    }

    fn ensure_redeemable(
        &self,
        row: &InvocationRow,
        target: &RedeemTarget<'_>,
        logical_session_id: Option<&str>,
        now: i64,
    ) -> Result<()> {
        if row.state != "pending" {
            return Err(GitError::conflict(
                "Cloud Git provider handle was already redeemed.",
            ));
        }
        if row.deadline_ms <= now as u64
            || row.created_at_ms.saturating_add(MAX_DEADLINE_MS) <= now as u64
        {
            self.exec(
                "UPDATE git_invocation SET state='expired', closed_at_ms=? WHERE invocation_id=?",
                vec![now.into(), row.invocation_id.as_str().into()],
            )?;
            return Err(GitError::denied("Cloud Git invocation expired."));
        }
        if let Some(logical) = logical_session_id
            && !logical.is_empty()
            && logical != row.logical_session_id
        {
            return Err(GitError::denied(
                "Cloud Git invocation audience does not match.",
            ));
        }
        if target.provider_id.trim().is_empty()
            || target.provider_service.trim().is_empty()
            || target.instance_id.trim().is_empty()
        {
            return Err(GitError::bad_request(
                "Provider id, service, and instance id are required.",
            ));
        }
        if !row.provider_id.is_empty()
            && (row.provider_id != target.provider_id
                || row.provider_service != target.provider_service
                || row.instance_id != target.instance_id
                || row.instance_generation != target.instance_generation
                || (row.boot_id.is_some() && row.boot_id.as_deref() != target.boot_id))
        {
            return Err(GitError::conflict(
                "Cloud Git provider instance no longer matches the pinned sandbox.",
            ));
        }
        Ok(())
    }

    pub(crate) fn redeem_handle(
        &self,
        handle: &str,
        target: &RedeemTarget<'_>,
        logical_session_id: Option<&str>,
        now: i64,
    ) -> Result<(InvocationRow, String)> {
        if !valid_handle_shape(handle) {
            return Err(GitError::denied("Invalid Cloud Git provider handle."));
        }
        let digest = handle_digest(handle);
        let Some(row) = self.invocation_by("handle_digest", &digest)? else {
            return Err(GitError::denied("Invalid Cloud Git provider handle."));
        };
        self.check_invocation(&row)?;
        self.ensure_redeemable(&row, target, logical_session_id, now)?;
        let capability = format!("{CAPABILITY_PREFIX}{}", canonical_hex32()?);
        self.exec(
            "UPDATE git_invocation SET state='active', capability_digest=?, provider_id=?, provider_service=?, instance_id=?, instance_generation=?, boot_id=? WHERE invocation_id=? AND state='pending'",
            vec![
                capability_digest(&capability).into(),
                target.provider_id.into(),
                target.provider_service.into(),
                target.instance_id.into(),
                (target.instance_generation as i64).into(),
                target.boot_id.into(),
                row.invocation_id.as_str().into(),
            ],
        )?;
        self.set_binding_target(TargetUpdate {
            session_id: &row.workspace_session_id,
            provider_id: target.provider_id,
            provider_service: target.provider_service,
            instance_id: target.instance_id,
            instance_generation: target.instance_generation,
            boot_id: target.boot_id,
            now,
        })?;
        let updated = self
            .invocation_by("invocation_id", &row.invocation_id)?
            .ok_or_else(|| {
                GitError::new(500, "git_invocation", "Cloud Git invocation disappeared.")
            })?;
        Ok((updated, capability))
    }

    pub(crate) fn verify_or_renew_capability(
        &self,
        capability: &str,
        now: i64,
        account: (u64, u64),
    ) -> Result<(InvocationRow, Option<BindingRow>)> {
        let (mut row, binding) = self.verify_capability(capability, now)?;
        if binding.is_none() && row.account != Some(account) {
            return Err(GitError::denied("Cloud Git account or policy changed."));
        }
        let deadline = now
            .saturating_add(300_000)
            .min(row.created_at_ms.saturating_add(MAX_DEADLINE_MS) as i64);
        self.exec(
            "UPDATE git_invocation SET deadline_ms=max(deadline_ms,?) WHERE invocation_id=? AND state='active'",
            vec![deadline.into(), row.invocation_id.as_str().into()],
        )?;
        row.deadline_ms = row.deadline_ms.max(deadline as u64);
        Ok((row, binding))
    }

    pub(crate) fn verify_capability(
        &self,
        capability: &str,
        now: i64,
    ) -> Result<(InvocationRow, Option<BindingRow>)> {
        let (row, binding) = self.active_capability(capability)?;
        self.check_invocation(&row)?;
        if row.deadline_ms <= now as u64
            || row.created_at_ms.saturating_add(MAX_DEADLINE_MS) <= now as u64
        {
            self.exec(
                "UPDATE git_invocation SET state='expired', closed_at_ms=? WHERE invocation_id=?",
                vec![now.into(), row.invocation_id.as_str().into()],
            )?;
            return Err(GitError::denied("Cloud Git capability expired."));
        }
        Ok((row, binding))
    }

    fn active_capability(&self, capability: &str) -> Result<(InvocationRow, Option<BindingRow>)> {
        if !valid_capability_shape(capability) {
            return Err(GitError::denied("Invalid Cloud Git capability."));
        }
        let digest = capability_digest(capability);
        let Some(row) = self.invocation_by("capability_digest", &digest)? else {
            return Err(GitError::denied("Invalid Cloud Git capability."));
        };
        let stored = self
            .rows(
                "SELECT capability_digest FROM git_invocation WHERE invocation_id=? LIMIT 1",
                vec![row.invocation_id.as_str().into()],
            )?
            .pop()
            .and_then(|value| value["capability_digest"].as_str().map(str::to_owned))
            .unwrap_or_default();
        if !constant_time_equal(&stored, &digest) {
            return Err(GitError::denied("Invalid Cloud Git capability."));
        }
        if row.state != "active" {
            return Err(GitError::denied(
                "Cloud Git capability is no longer active.",
            ));
        }
        let binding = self
            .load_binding(&row.workspace_session_id)?
            .or(self.load_binding(&row.root_session_id)?);
        if let Some(binding) = binding {
            if binding.binding_generation != row.binding_generation
                || binding.owner != row.owner
                || binding.repo != row.repo
            {
                return Err(GitError::denied("Cloud Git capability is stale."));
            }
            return Ok((row, Some(binding)));
        }
        if row.binding_generation != 0 || !row.owner.is_empty() || !row.repo.is_empty() {
            return Err(GitError::denied("Cloud Git capability is stale."));
        }
        Ok((row, None))
    }

    pub(crate) fn close_invocation(
        &self,
        handle_or_id: &str,
        now: i64,
    ) -> Result<Option<InvocationRow>> {
        let row = if valid_handle_shape(handle_or_id) {
            self.invocation_by("handle_digest", &handle_digest(handle_or_id))?
        } else if valid_capability_shape(handle_or_id) {
            self.invocation_by("capability_digest", &capability_digest(handle_or_id))?
        } else {
            self.invocation_by("invocation_id", handle_or_id)?
        };
        let Some(row) = row else {
            return Ok(None);
        };
        self.exec(
            "UPDATE git_invocation SET state='closed', closed_at_ms=? WHERE invocation_id=?",
            vec![now.into(), row.invocation_id.as_str().into()],
        )?;
        self.exec(
            "UPDATE git_permit SET state='expired', updated_at_ms=? WHERE invocation_id=? AND state='issued'",
            vec![now.into(), row.invocation_id.as_str().into()],
        )?;
        Ok(Some(row))
    }
}

#[allow(dead_code)]
pub(crate) fn zero_oid() -> String {
    "0".repeat(40)
}

#[allow(dead_code)]
pub(crate) fn invocation_json(row: &InvocationRow) -> Value {
    json!({
        "invocation_id": row.invocation_id,
        "kind": row.kind,
        "root_session_id": row.root_session_id,
        "workspace_session_id": row.workspace_session_id,
        "binding_generation": row.binding_generation,
        "owner": row.owner,
        "repo": row.repo,
        "provider_id": row.provider_id,
        "provider_service": row.provider_service,
        "instance_id": row.instance_id,
        "instance_generation": row.instance_generation,
        "deadline_ms": row.deadline_ms,
        "state": row.state,
    })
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
