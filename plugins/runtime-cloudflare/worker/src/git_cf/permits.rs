use serde_json::{Value, json};

use super::db::{Db, GitError, Result};
use super::grants::canonical_hex32;

pub(crate) fn check_authorization(
    authorization: &str,
    access: nacho_contracts::github::GithubCloudWritePolicy,
) -> Result<()> {
    use nacho_contracts::github::GithubCloudWritePolicy::{Ask, FullAccess};

    match (authorization, access) {
        ("current_full_access", FullAccess)
        | ("thread_grant" | "approved_once", Ask | FullAccess) => Ok(()),
        _ => Err(GitError::denied(
            "Cloud GitHub push is not permitted by current policy.",
        )),
    }
}

pub(crate) const PERMIT_CLAIM_WINDOW_MS: u64 = 120_000;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct PermitRow {
    pub permit_id: String,
    pub invocation_id: String,
    pub decision_id: Option<String>,
    pub write_request_id: Option<String>,
    pub authorization: String,
    pub binding_generation: u64,
    pub credential_generation: u64,
    pub policy_revision: u64,
    pub owner: String,
    pub repo: String,
    pub repo_id: Option<u64>,
    pub ref_name: String,
    pub old_oid: String,
    pub new_oid: String,
    pub proof_verdict: Option<String>,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub state: String,
}

pub(crate) struct NewPermit<'a> {
    pub invocation_id: &'a str,
    pub decision_id: Option<&'a str>,
    pub write_request_id: Option<&'a str>,
    pub authorization: &'a str,
    pub binding_generation: u64,
    pub credential_generation: u64,
    pub policy_revision: u64,
    pub owner: &'a str,
    pub repo: &'a str,
    pub repo_id: Option<u64>,
    pub ref_name: &'a str,
    pub old_oid: &'a str,
    pub new_oid: &'a str,
    pub proof_verdict: Option<&'a str>,
    pub now: i64,
}

pub(crate) struct ClaimTuple<'a> {
    pub invocation_id: &'a str,
    pub binding_generation: u64,
    pub credential_generation: u64,
    pub policy_revision: u64,
    pub owner: &'a str,
    pub repo: &'a str,
    pub ref_name: &'a str,
    pub old_oid: &'a str,
    pub new_oid: &'a str,
    pub now: i64,
}

fn parse_permit(row: &Value) -> Option<PermitRow> {
    Some(PermitRow {
        permit_id: row["permit_id"].as_str()?.to_owned(),
        invocation_id: row["invocation_id"].as_str()?.to_owned(),
        decision_id: row["decision_id"].as_str().map(str::to_owned),
        write_request_id: row["write_request_id"].as_str().map(str::to_owned),
        authorization: row["authorization"].as_str()?.to_owned(),
        binding_generation: row["binding_generation"].as_u64()?,
        credential_generation: row["credential_generation"].as_u64()?,
        policy_revision: row["policy_revision"].as_u64()?,
        owner: row["owner"].as_str()?.to_owned(),
        repo: row["repo"].as_str()?.to_owned(),
        repo_id: row["repo_id"].as_u64(),
        ref_name: row["ref_name"].as_str()?.to_owned(),
        old_oid: row["old_oid"].as_str()?.to_owned(),
        new_oid: row["new_oid"].as_str()?.to_owned(),
        proof_verdict: row["proof_verdict"].as_str().map(str::to_owned),
        issued_at_ms: row["issued_at_ms"].as_u64()?,
        expires_at_ms: row["expires_at_ms"].as_u64()?,
        state: row["state"].as_str()?.to_owned(),
    })
}

pub(crate) fn validate_oid(oid: &str, label: &str) -> Result<()> {
    let valid = oid.len() == 40
        && oid
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if valid {
        Ok(())
    } else {
        Err(GitError::bad_request(format!(
            "{label} must be a lowercase 40-hex object id."
        )))
    }
}

pub(crate) fn validate_ref_name(ref_name: &str) -> Result<()> {
    let prefix = if ref_name.starts_with("refs/heads/") {
        "refs/heads/"
    } else if ref_name.starts_with("refs/tags/") {
        "refs/tags/"
    } else {
        return Err(GitError::bad_request("Invalid Git ref."));
    };
    if ref_name.len() <= prefix.len()
        || ref_name.len() > 255
        || ref_name.chars().any(|ch| ch.is_control() || ch.is_whitespace() || ch == '\\')
        || ref_name.contains("..")
        || ref_name.contains("@{")
        || ref_name.ends_with('/')
        || ref_name.ends_with('.')
        || ref_name
            .chars()
            .any(|ch| matches!(ch, '~' | '^' | ':' | '?' | '*' | '['))
        || ref_name
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == ".." || part.ends_with(".lock"))
    {
        return Err(GitError::bad_request("Invalid Git ref."));
    }
    Ok(())
}

struct OwnedPermit {
    permit_id: String,
    invocation_id: String,
    decision_id: Option<String>,
    write_request_id: Option<String>,
    authorization: String,
    binding_generation: u64,
    credential_generation: u64,
    policy_revision: u64,
    owner: String,
    repo: String,
    repo_id: Option<u64>,
    ref_name: String,
    old_oid: String,
    new_oid: String,
    proof_verdict: Option<String>,
    now: i64,
    issued: u64,
    expires: u64,
}

fn issue_permit_tx(db: &Db, permit: OwnedPermit) -> Result<Value> {
    db.exec(
        "UPDATE git_permit SET state='expired', updated_at_ms=? WHERE invocation_id=? AND state='issued' AND expires_at_ms<=?",
        vec![
            permit.now.into(),
            permit.invocation_id.as_str().into(),
            permit.now.into(),
        ],
    )?;
    let active = db.rows(
        "SELECT permit_id FROM git_permit WHERE invocation_id=? AND state='issued' AND expires_at_ms>? LIMIT 33",
        vec![permit.invocation_id.as_str().into(), permit.now.into()],
    )?;
    if active.len() > 32 {
        return Err(GitError::conflict(
            "Too many active Cloud Git permits for this invocation.",
        ));
    }
    db.exec(
        "INSERT INTO git_permit(permit_id,invocation_id,decision_id,write_request_id,authorization,binding_generation,credential_generation,policy_revision,owner,repo,repo_id,ref_name,old_oid,new_oid,proof_verdict,issued_at_ms,expires_at_ms,state,updated_at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,'issued',?)",
        vec![
            permit.permit_id.as_str().into(),
            permit.invocation_id.as_str().into(),
            permit.decision_id.into(),
            permit.write_request_id.into(),
            permit.authorization.as_str().into(),
            (permit.binding_generation as i64).into(),
            (permit.credential_generation as i64).into(),
            (permit.policy_revision as i64).into(),
            permit.owner.as_str().into(),
            permit.repo.as_str().into(),
            permit.repo_id.map(|id| id as i64).into(),
            permit.ref_name.as_str().into(),
            permit.old_oid.as_str().into(),
            permit.new_oid.as_str().into(),
            permit.proof_verdict.into(),
            (permit.issued as i64).into(),
            (permit.expires as i64).into(),
            permit.now.into(),
        ],
    )?;
    Ok(json!({"permit_id": permit.permit_id, "state": "issued", "expires_at_ms": permit.expires}))
}

impl Db {
    pub(crate) fn issue_permit(&self, permit: NewPermit<'_>) -> Result<PermitRow> {
        validate_oid(permit.old_oid, "old oid")?;
        validate_oid(permit.new_oid, "new oid")?;
        validate_ref_name(permit.ref_name)?;
        if permit.new_oid.bytes().all(|byte| byte == b'0')
            && permit.old_oid.bytes().all(|byte| byte == b'0')
        {
            return Err(GitError::bad_request("Permit old and new oids must differ."));
        }
        if permit.old_oid == permit.new_oid {
            return Err(GitError::bad_request("Permit old and new oids must differ."));
        }
        let permit_id = format!("gitp_{}", &canonical_hex32()?[..16]);
        let now = permit.now;
        let issued = now.max(0) as u64;
        let expires = issued.saturating_add(PERMIT_CLAIM_WINDOW_MS);
        let owned = OwnedPermit {
            permit_id: permit_id.clone(),
            invocation_id: permit.invocation_id.to_owned(),
            decision_id: permit.decision_id.map(str::to_owned),
            write_request_id: permit.write_request_id.map(str::to_owned),
            authorization: permit.authorization.to_owned(),
            binding_generation: permit.binding_generation,
            credential_generation: permit.credential_generation,
            policy_revision: permit.policy_revision,
            owner: permit.owner.to_owned(),
            repo: permit.repo.to_owned(),
            repo_id: permit.repo_id,
            ref_name: permit.ref_name.to_owned(),
            old_oid: permit.old_oid.to_owned(),
            new_oid: permit.new_oid.to_owned(),
            proof_verdict: permit.proof_verdict.map(str::to_owned),
            now,
            issued,
            expires,
        };
        self.transaction_value(move |db| issue_permit_tx(&db, owned))?;
        let row = self
            .rows(
                "SELECT * FROM git_permit WHERE permit_id=? LIMIT 1",
                vec![permit_id.as_str().into()],
            )?
            .pop()
            .and_then(|value| parse_permit(&value))
            .ok_or_else(|| GitError::new(500, "git_permit", "Cloud Git permit was not stored."))?;
        Ok(row)
    }

    pub(crate) fn claim_permit(&self, tuple: ClaimTuple<'_>) -> Result<PermitRow> {
        let invocation_id = tuple.invocation_id.to_owned();
        let owner = tuple.owner.to_owned();
        let repo = tuple.repo.to_owned();
        let ref_name = tuple.ref_name.to_owned();
        let old_oid = tuple.old_oid.to_owned();
        let new_oid = tuple.new_oid.to_owned();
        let binding_generation = tuple.binding_generation;
        let credential_generation = tuple.credential_generation;
        let policy_revision = tuple.policy_revision;
        let now = tuple.now;
        let value = self.transaction_value(move |db| {
            let rows = db.rows(
                "UPDATE git_permit SET state='claimed', claimed_at_ms=?, updated_at_ms=? WHERE state='issued' AND expires_at_ms>? AND invocation_id=? AND owner=? AND repo=? AND ref_name=? AND old_oid=? AND new_oid=? AND binding_generation=? AND credential_generation=? AND policy_revision=? RETURNING *",
                vec![
                    now.into(),
                    now.into(),
                    now.into(),
                    invocation_id.as_str().into(),
                    owner.as_str().into(),
                    repo.as_str().into(),
                    ref_name.as_str().into(),
                    old_oid.as_str().into(),
                    new_oid.as_str().into(),
                    (binding_generation as i64).into(),
                    (credential_generation as i64).into(),
                    (policy_revision as i64).into(),
                ],
            )?;
            let row = rows
                .into_iter()
                .next()
                .ok_or_else(|| GitError::new(403, "permit_unavailable", "No matching Cloud Git permit is available."))?;
            Ok(row)
        })?;
        parse_permit(&value).ok_or_else(|| GitError::new(500, "git_permit", "Cloud Git permit claim failed."))
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn peek_claimable_permit(&self, tuple: ClaimTuple<'_>) -> Result<PermitRow> {
        let row = self
            .rows(
                "SELECT * FROM git_permit WHERE state='issued' AND expires_at_ms>? AND invocation_id=? AND owner=? AND repo=? AND ref_name=? AND old_oid=? AND new_oid=? AND binding_generation=? AND credential_generation=? AND policy_revision=? LIMIT 1",
                vec![
                    tuple.now.into(),
                    tuple.invocation_id.into(),
                    tuple.owner.into(),
                    tuple.repo.into(),
                    tuple.ref_name.into(),
                    tuple.old_oid.into(),
                    tuple.new_oid.into(),
                    (tuple.binding_generation as i64).into(),
                    (tuple.credential_generation as i64).into(),
                    (tuple.policy_revision as i64).into(),
                ],
            )?
            .pop();
        row.as_ref()
            .and_then(parse_permit)
            .ok_or_else(|| GitError::new(403, "permit_unavailable", "No matching Cloud Git permit is available."))
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn list_permits(&self, invocation_id: &str) -> Result<Vec<PermitRow>> {
        let rows = self.rows(
            "SELECT * FROM git_permit WHERE invocation_id=? ORDER BY issued_at_ms ASC",
            vec![invocation_id.into()],
        )?;
        Ok(rows.iter().filter_map(parse_permit).collect())
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn finish_permit(&self, permit_id: &str, next_state: &str, now: i64) -> Result<bool> {
        if !matches!(next_state, "spent" | "failed" | "unknown" | "expired") {
            return Err(GitError::bad_request("Invalid terminal permit state."));
        }
        let current = self
            .rows(
                "SELECT state FROM git_permit WHERE permit_id=? LIMIT 1",
                vec![permit_id.into()],
            )?
            .pop()
            .and_then(|row| row["state"].as_str().map(str::to_owned));
        match current.as_deref() {
            Some("issued" | "claimed") => {}
            _ => return Ok(false),
        }
        let spent = if next_state == "spent" { now } else { 0 };
        self.exec(
            "UPDATE git_permit SET state=?, spent_at_ms=CASE WHEN ? THEN ? ELSE spent_at_ms END, updated_at_ms=? WHERE permit_id=? AND state IN ('issued','claimed')",
            vec![
                next_state.into(),
                if next_state == "spent" { 1i64 } else { 0i64 }.into(),
                spent.into(),
                now.into(),
                permit_id.into(),
            ],
        )?;
        Ok(true)
    }

    #[allow(dead_code)]
    pub(crate) fn update_permit_state(
        &self,
        permit_id: &str,
        next_state: &str,
        now: i64,
    ) -> Result<()> {
        let spent = if next_state == "spent" { now } else { 0 };
        self.exec(
            "UPDATE git_permit SET state=?, spent_at_ms=CASE WHEN ? THEN ? ELSE spent_at_ms END, updated_at_ms=? WHERE permit_id=?",
            vec![
                next_state.into(),
                if next_state == "spent" { 1i64 } else { 0i64 }.into(),
                spent.into(),
                now.into(),
                permit_id.into(),
            ],
        )
    }
}
