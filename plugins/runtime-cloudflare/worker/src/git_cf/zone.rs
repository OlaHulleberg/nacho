use super::{
    db::{Db, GitError, Result},
    grants::InvocationRow,
};
use nacho_contracts::permissions::*;
use nacho_github::policy_rules;

fn denied(code: &'static str) -> GitError {
    GitError::new(403, code, code)
}
fn disabled() -> GitError {
    denied("github_disabled")
}

impl Db {
    pub(crate) fn session_zone(&self, id: &str) -> Result<String> {
        let row = self
            .rows(
                "SELECT value FROM kv WHERE namespace='sessions' AND key=?",
                vec![id.into()],
            )?
            .pop()
            .ok_or_else(disabled)?;
        let meta: nacho_contracts::session::SessionMeta =
            serde_json::from_str(row["value"].as_str().ok_or_else(disabled)?)
                .map_err(|_| disabled())?;
        if meta.id != id || !valid_zone_id(&meta.zone_id) {
            return Err(disabled());
        }
        Ok(meta.zone_id)
    }

    pub(crate) fn zone_grants(&self, zone: &str) -> Result<Grants> {
        let specs: Vec<_> = policy_rules::registrations("nacho.github")
            .into_iter()
            .map(|r| r.spec)
            .collect();
        let mut next = zone.to_owned();
        let mut chain = vec![];
        loop {
            if chain.len() > 64 {
                return Err(disabled());
            }
            let row = self
                .rows(
                    "SELECT value FROM kv WHERE namespace='permissions_zones' AND key=?",
                    vec![next.as_str().into()],
                )?
                .pop();
            let Some(row) = row else {
                if next == ROOT_ZONE_ID {
                    chain.push(Grants::new());
                    break;
                }
                return Err(disabled());
            };
            let record: ZoneGrants =
                serde_json::from_str(row["value"].as_str().ok_or_else(disabled)?)
                    .map_err(|_| disabled())?;
            if record.zone_id != next {
                return Err(disabled());
            }
            chain.push(record.grants);
            if next == ROOT_ZONE_ID {
                break;
            }
            next = record.parent_zone_id.ok_or_else(disabled)?;
        }
        let mut result = Grants::new();
        for s in specs {
            let mut value = chain
                .last()
                .and_then(|r| r.get(&s.id))
                .unwrap_or(&s.default_value)
                .clone();
            for child in chain.iter().rev().skip(1) {
                let requested = child
                    .get(&s.id)
                    .or(s.isolated_default.as_ref())
                    .ok_or_else(disabled)?;
                value = meet(&s, &value, requested).map_err(|_| disabled())?;
            }
            result.insert(s.id, value);
        }
        Ok(result)
    }

    pub(crate) fn authorize_repo(
        &self,
        zone: &str,
        repo: Option<(&str, &str)>,
        write: bool,
    ) -> Result<Grants> {
        let grants = self.zone_grants(zone)?;
        policy_rules::require_access(&grants, repo, write).map_err(denied)?;
        Ok(grants)
    }

    pub(crate) fn check_invocation(&self, row: &InvocationRow) -> Result<()> {
        if self.session_zone(&row.logical_session_id)? != row.zone_id {
            return Err(disabled());
        }
        self.check_binding_zone(&row.zone_id, &row.owner, &row.repo)
    }

    pub(crate) fn check_binding_zone(&self, zone: &str, owner: &str, repo: &str) -> Result<()> {
        let grants = self.zone_grants(zone)?;
        if !matches!(grants.get("github.access"),Some(PermissionValue::Enum(v)) if v!="disabled") {
            return Err(disabled());
        }
        if owner.is_empty()
            && (zone != ROOT_ZONE_ID
                || grants.get("github.repos")
                    != Some(&PermissionValue::Allowlist(AllowlistValue::Unrestricted)))
        {
            return Err(denied("repo_binding_required"));
        }
        policy_rules::require_access(&grants, Some((owner, repo)), false).map_err(denied)
    }
}
