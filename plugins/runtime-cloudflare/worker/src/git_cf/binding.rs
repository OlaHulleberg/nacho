use serde_json::Value;

use super::db::{Db, GitError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CanonicalRepo {
    pub owner: String,
    pub repo: String,
    pub canonical: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub(crate) struct BindingRow {
    pub session_id: String,
    pub workspace_session_id: String,
    pub project_id: String,
    pub owner: String,
    pub repo: String,
    pub repo_id: Option<u64>,
    pub origin: String,
    pub binding_generation: u64,
    pub credential_generation: u64,
    pub policy_revision: u64,
    pub provider_id: String,
    pub provider_service: String,
    pub instance_id: String,
    pub instance_generation: u64,
    pub boot_id: Option<String>,
    pub updated_at_ms: u64,
}

pub(crate) struct TargetUpdate<'a> {
    pub session_id: &'a str,
    pub provider_id: &'a str,
    pub provider_service: &'a str,
    pub instance_id: &'a str,
    pub instance_generation: u64,
    pub boot_id: Option<&'a str>,
    pub now: i64,
}

pub(crate) struct UpsertBinding<'a> {
    pub session_id: &'a str,
    pub workspace_session_id: &'a str,
    pub project_id: &'a str,
    pub origin: &'a str,
    pub repo_id: Option<u64>,
    pub now: i64,
}

fn segment_valid(segment: &str) -> bool {
    !segment.is_empty()
        && segment != "."
        && segment != ".."
        && segment.len() <= 100
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        && !segment.ends_with(".git")
}

#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn valid_repo_parts(owner: &str, repo: &str) -> bool {
    segment_valid(owner) && segment_valid(repo)
}

fn normalize_repo_path(path: &str) -> Result<(String, String)> {
    if path.starts_with('/') || path.ends_with('/') {
        return Err(GitError::bad_request("Invalid GitHub repository origin."));
    }
    let without_git = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = without_git
        .split_once('/')
        .ok_or_else(|| GitError::bad_request("Invalid GitHub repository origin."))?;
    if repo.contains('/') || !segment_valid(owner) || !segment_valid(repo) {
        return Err(GitError::bad_request("Invalid GitHub repository origin."));
    }
    Ok((owner.to_owned(), repo.to_owned()))
}

fn reject_unsafe_origin(raw: &str) -> Result<()> {
    let bad = raw.is_empty()
        || raw.len() > 512
        || raw.chars().any(|ch| ch.is_control() || ch.is_whitespace())
        || raw.contains(['?', '#', '\\'])
        || raw.contains('@')
            && !raw.starts_with("git@github.com:")
            && !raw.starts_with("ssh://git@github.com/")
        || raw.to_ascii_lowercase().contains("%2")
        || raw.contains("..");
    if bad {
        return Err(GitError::bad_request("Invalid GitHub repository origin."));
    }
    Ok(())
}

pub(crate) fn parse_origin(raw: &str) -> Result<CanonicalRepo> {
    let input = raw.trim();
    reject_unsafe_origin(input)?;
    let path = if let Some(rest) = input.strip_prefix("https://") {
        let (authority, path) = rest
            .split_once('/')
            .ok_or_else(|| GitError::bad_request("Invalid GitHub repository origin."))?;
        if authority != "github.com" {
            return Err(GitError::bad_request("Invalid GitHub repository origin."));
        }
        path
    } else if let Some(path) = input.strip_prefix("git@github.com:") {
        path
    } else if let Some(rest) = input.strip_prefix("ssh://") {
        let (authority, path) = rest
            .split_once('/')
            .ok_or_else(|| GitError::bad_request("Invalid GitHub repository origin."))?;
        if authority != "git@github.com" {
            return Err(GitError::bad_request("Invalid GitHub repository origin."));
        }
        path
    } else {
        return Err(GitError::bad_request("Invalid GitHub repository origin."));
    };
    if path.starts_with('/') || path.contains("//") {
        return Err(GitError::bad_request("Invalid GitHub repository origin."));
    }
    let (owner, repo) = normalize_repo_path(path)?;
    Ok(CanonicalRepo {
        canonical: format!("https://github.com/{owner}/{repo}.git"),
        owner,
        repo,
    })
}

fn parse_binding_row(row: &Value) -> Option<BindingRow> {
    Some(BindingRow {
        session_id: row["session_id"].as_str()?.to_owned(),
        workspace_session_id: row["workspace_session_id"].as_str()?.to_owned(),
        project_id: row["project_id"].as_str()?.to_owned(),
        owner: row["owner"].as_str()?.to_owned(),
        repo: row["repo"].as_str()?.to_owned(),
        repo_id: row["repo_id"].as_u64(),
        origin: row["origin"].as_str()?.to_owned(),
        binding_generation: row["binding_generation"].as_u64()?,
        credential_generation: row["credential_generation"].as_u64().unwrap_or_default(),
        policy_revision: row["policy_revision"].as_u64().unwrap_or_default(),
        provider_id: row["provider_id"].as_str().unwrap_or_default().to_owned(),
        provider_service: row["provider_service"].as_str().unwrap_or_default().to_owned(),
        instance_id: row["instance_id"].as_str().unwrap_or_default().to_owned(),
        instance_generation: row["instance_generation"].as_u64().unwrap_or_default(),
        boot_id: row["boot_id"].as_str().map(str::to_owned),
        updated_at_ms: row["updated_at_ms"].as_u64().unwrap_or_default(),
    })
}

impl Db {
    pub(crate) fn load_binding(&self, session_id: &str) -> Result<Option<BindingRow>> {
        let row = self
            .rows(
                "SELECT * FROM git_binding WHERE session_id=? LIMIT 1",
                vec![session_id.into()],
            )?
            .pop();
        Ok(row.as_ref().and_then(parse_binding_row))
    }

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn load_binding_for_workspace(
        &self,
        workspace_session_id: &str,
    ) -> Result<Option<BindingRow>> {
        let direct = self.load_binding(workspace_session_id)?;
        if direct.is_some() {
            return Ok(direct);
        }
        let row = self
            .rows(
                "SELECT * FROM git_binding WHERE workspace_session_id=? LIMIT 1",
                vec![workspace_session_id.into()],
            )?
            .pop();
        Ok(row.as_ref().and_then(parse_binding_row))
    }

    pub(crate) fn upsert_binding(&self, input: UpsertBinding<'_>) -> Result<(BindingRow, bool)> {
        let parsed = parse_origin(input.origin)?;
        let existing = self.load_binding(input.session_id)?;
        let same_target = existing.as_ref().is_some_and(|row| {
            row.owner == parsed.owner
                && row.repo == parsed.repo
                && row.project_id == input.project_id
                && row.workspace_session_id == input.workspace_session_id
        });
        if same_target {
            if let Some(row) = existing.as_ref()
                && row.repo_id.is_none()
                && input.repo_id.is_some()
            {
                self.exec(
                    "UPDATE git_binding SET repo_id=?, updated_at_ms=? WHERE session_id=?",
                    vec![
                        input.repo_id.map(|id| id as i64).into(),
                        input.now.into(),
                        input.session_id.into(),
                    ],
                )?;
            }
            let updated = self
                .load_binding(input.session_id)?
                .ok_or_else(|| GitError::new(500, "git_binding", "Cloud Git binding was not stored."))?;
            return Ok((updated, false));
        }
        let generation = existing
            .as_ref()
            .map_or(1, |row| row.binding_generation.saturating_add(1));
        self.exec(
            "INSERT INTO git_binding(session_id,workspace_session_id,project_id,owner,repo,repo_id,origin,binding_generation,credential_generation,policy_revision,updated_at_ms) VALUES(?,?,?,?,?,?,?,?,0,0,?) ON CONFLICT(session_id) DO UPDATE SET workspace_session_id=excluded.workspace_session_id,project_id=excluded.project_id,owner=excluded.owner,repo=excluded.repo,repo_id=excluded.repo_id,origin=excluded.origin,binding_generation=excluded.binding_generation,updated_at_ms=excluded.updated_at_ms",
            vec![
                input.session_id.into(),
                input.workspace_session_id.into(),
                input.project_id.into(),
                parsed.owner.into(),
                parsed.repo.into(),
                input.repo_id.map(|id| id as i64).into(),
                parsed.canonical.into(),
                (generation as i64).into(),
                input.now.into(),
            ],
        )?;
        let row = self
            .load_binding(input.session_id)?
            .ok_or_else(|| GitError::new(500, "git_binding", "Cloud Git binding was not stored."))?;
        Ok((row, true))
    }

    pub(crate) fn ensure_binding_account_generation(
        &self,
        session_id: &str,
        credential_generation: u64,
        policy_revision: u64,
        now: i64,
    ) -> Result<(BindingRow, bool)> {
        let row = self
            .load_binding(session_id)?
            .ok_or_else(|| GitError::new(404, "workspace_not_bound", "Workspace has no Cloud Git binding."))?;
        if row.credential_generation != credential_generation {
            let generation = row.binding_generation.saturating_add(1);
            self.exec(
                "UPDATE git_binding SET binding_generation=?,credential_generation=?,policy_revision=?,updated_at_ms=? WHERE session_id=?",
                vec![
                    (generation as i64).into(),
                    (credential_generation as i64).into(),
                    (policy_revision as i64).into(),
                    now.into(),
                    session_id.into(),
                ],
            )?;
            let updated = self
                .load_binding(session_id)?
                .ok_or_else(|| GitError::new(500, "git_binding", "Cloud Git binding was not stored."))?;
            return Ok((updated, true));
        }
        if row.policy_revision != policy_revision {
            self.exec(
                "UPDATE git_binding SET policy_revision=?,updated_at_ms=? WHERE session_id=?",
                vec![(policy_revision as i64).into(), now.into(), session_id.into()],
            )?;
            return Ok((self.load_binding(session_id)?.unwrap_or(row), false));
        }
        Ok((row, false))
    }

    pub(crate) fn verify_repo_identity(
        &self,
        session_id: &str,
        repo_id: u64,
        full_name: &str,
    ) -> Result<BindingRow> {
        let row = self
            .load_binding(session_id)?
            .ok_or_else(|| GitError::new(404, "workspace_not_bound", "Workspace has no Cloud Git binding."))?;
        let expected_full_name = format!("{}/{}", row.owner, row.repo);
        if !full_name.eq_ignore_ascii_case(&expected_full_name) {
            return Err(GitError::conflict(
                "Repository identity changed. Rebind the workspace project before pushing.",
            ));
        }
        if let Some(stored) = row.repo_id
            && stored != repo_id
        {
            return Err(GitError::conflict(
                "Repository was replaced. Rebind the workspace project before pushing.",
            ));
        }
        if row.repo_id.is_none() {
            self.exec(
                "UPDATE git_binding SET repo_id=? WHERE session_id=?",
                vec![(repo_id as i64).into(), session_id.into()],
            )?;
        }
        self.load_binding(session_id)?
            .ok_or_else(|| GitError::new(500, "git_binding", "Cloud Git binding was not stored."))
    }

    pub(crate) fn set_binding_target(&self, update: TargetUpdate<'_>) -> Result<()> {
        self.exec(
            "UPDATE git_binding SET provider_id=?,provider_service=?,instance_id=?,instance_generation=?,boot_id=?,updated_at_ms=? WHERE session_id=?",
            vec![
                update.provider_id.into(),
                update.provider_service.into(),
                update.instance_id.into(),
                (update.instance_generation as i64).into(),
                update.boot_id.into(),
                update.now.into(),
                update.session_id.into(),
            ],
        )
    }
}
