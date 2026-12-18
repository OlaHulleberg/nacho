use std::collections::BTreeMap;

use nacho_contracts::github::{
    GithubAuthMode, GithubCloudAccountView, GithubCloudRepoPolicy, GithubCloudWritePolicy,
};
use serde_json::Value;

#[cfg(target_arch = "wasm32")]
use worker::SqlStorageValue as Param;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthorityError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl AuthorityError {
    pub(crate) fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

pub(crate) type Result<T> = std::result::Result<T, AuthorityError>;

pub(crate) const CAPABILITY_VERSION: u32 = 1;

pub(crate) struct ConnectRecord<'a> {
    pub token: &'a str,
    pub auth_mode: &'a str,
    pub identity: &'a str,
    pub app_id: Option<&'a str>,
    pub installation_id: Option<&'a str>,
    pub expected_generation: u64,
    pub expected_policy_revision: u64,
    pub now: i64,
}

pub(crate) struct PolicyUpdate<'a> {
    pub policy: GithubCloudWritePolicy,
    pub repo_policies: Option<&'a [GithubCloudRepoPolicy]>,
    pub expected_generation: Option<u64>,
    pub expected_policy_revision: u64,
    pub now: i64,
}

pub(crate) struct DeleteRepoPolicy<'a> {
    pub owner: &'a str,
    pub repo: &'a str,
    pub expected_generation: Option<u64>,
    pub expected_policy_revision: u64,
    pub now: i64,
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct Db(pub worker::SqlStorage);
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Db(pub std::sync::Mutex<rusqlite::Connection>);

#[derive(Debug, Clone)]
pub(crate) struct AccountRow {
    pub connected: bool,
    pub token: Option<String>,
    pub auth_mode: Option<String>,
    pub identity: Option<String>,
    pub app_id: Option<String>,
    pub installation_id: Option<String>,
    pub credential_generation: u64,
    pub policy: GithubCloudWritePolicy,
    pub policy_revision: u64,
    pub repo_policies: Vec<GithubCloudRepoPolicy>,
    pub warning: Option<String>,
    pub updated_at_ms: u64,
}

impl Default for AccountRow {
    fn default() -> Self {
        Self {
            connected: false,
            token: None,
            auth_mode: None,
            identity: None,
            app_id: None,
            installation_id: None,
            credential_generation: 0,
            policy: GithubCloudWritePolicy::FullAccess,
            policy_revision: 0,
            repo_policies: Vec::new(),
            warning: None,
            updated_at_ms: 0,
        }
    }
}

impl AccountRow {
    pub(crate) fn view(&self) -> GithubCloudAccountView {
        GithubCloudAccountView {
            connected: self.connected,
            auth_mode: parse_auth_mode(self.auth_mode.as_deref()),
            account: self.identity.clone(),
            app_id: self.app_id.clone(),
            installation_id: self.installation_id.clone(),
            credential_generation: self.credential_generation,
            policy: self.policy,
            policy_revision: self.policy_revision,
            warning: self.warning.clone(),
            capability_version: CAPABILITY_VERSION,
            updated_at_ms: (self.updated_at_ms > 0).then_some(self.updated_at_ms),
            repo_policies: self.repo_policies.clone(),
        }
    }
}

fn parse_auth_mode(raw: Option<&str>) -> Option<GithubAuthMode> {
    match raw {
        Some("token") => Some(GithubAuthMode::Token),
        Some("app_installation") => Some(GithubAuthMode::AppInstallation),
        _ => None,
    }
}

fn storage_failure() -> AuthorityError {
    AuthorityError::new(500, "github_account_storage", "Cloud GitHub storage is unavailable.")
}

fn decode_repo_policies(raw: &str) -> Vec<GithubCloudRepoPolicy> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn encode_repo_policies(policies: &[GithubCloudRepoPolicy]) -> Result<String> {
    serde_json::to_string(policies)
        .map_err(|_| AuthorityError::new(400, "invalid_policy", "Invalid repository policy."))
}

#[cfg(target_arch = "wasm32")]
impl Db {
    pub(crate) fn initialize(&self) -> Result<()> {
        self.0
            .exec(include_str!("schema.sql"), Vec::new())
            .map_err(|_| storage_failure())?;
        Ok(())
    }

    fn rows(&self, sql: &str, params: Vec<Param>) -> Result<Vec<Value>> {
        self.0
            .exec(sql, params)
            .and_then(|cursor| cursor.to_array())
            .map_err(|_| storage_failure())
    }

    fn exec(&self, sql: &str, params: Vec<Param>) -> Result<()> {
        self.0.exec(sql, params).map_err(|_| storage_failure())?;
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Db {
    pub(crate) fn initialize(&self) -> Result<()> {
        let conn = self.0.lock().map_err(|_| storage_failure())?;
        conn.execute_batch(include_str!("schema.sql"))
            .map_err(|_| storage_failure())?;
        Ok(())
    }

    pub(crate) fn rows(&self, sql: &str, params: Vec<Value>) -> Result<Vec<Value>> {
        use rusqlite::{params_from_iter, types::Value as Bound};
        let values = params.into_iter().map(|param| match param {
            Value::Null => Bound::Null,
            Value::Number(number) => Bound::Integer(number.as_i64().unwrap_or_default()),
            Value::String(text) => Bound::Text(text),
            _ => Bound::Null,
        });
        let conn = self.0.lock().map_err(|_| storage_failure())?;
        let mut stmt = conn.prepare(sql).map_err(|_| storage_failure())?;
        let names: Vec<String> = stmt.column_names().map(str::to_owned).collect();
        let rows = stmt
            .query_map(params_from_iter(values), |row| {
                let mut item = serde_json::Map::new();
                for (index, name) in names.iter().enumerate() {
                    let value = match row.get::<_, Bound>(index)? {
                        Bound::Null => Value::Null,
                        Bound::Integer(number) => number.into(),
                        Bound::Text(text) => text.into(),
                        _ => Value::Null,
                    };
                    item.insert(name.clone(), value);
                }
                Ok(Value::Object(item))
            })
            .map_err(|_| storage_failure())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|_| storage_failure())?);
        }
        Ok(out)
    }

    fn exec(&self, sql: &str, params: Vec<Value>) -> Result<()> {
        use rusqlite::{params_from_iter, types::Value as Bound};
        let values = params.into_iter().map(|param| match param {
            Value::Null => Bound::Null,
            Value::Number(number) => Bound::Integer(number.as_i64().unwrap_or_default()),
            Value::String(text) => Bound::Text(text),
            _ => Bound::Null,
        });
        let conn = self.0.lock().map_err(|_| storage_failure())?;
        conn.execute(sql, params_from_iter(values))
            .map_err(|_| storage_failure())?;
        Ok(())
    }
}

impl Db {
    pub(crate) fn ensure_row(&self, now: i64) -> Result<()> {
        self.exec(
            "INSERT OR IGNORE INTO github_cloud_account(id,connected,credential_generation,policy,policy_revision,repo_policies_json,created_at_ms,updated_at_ms) VALUES(1,0,0,'full_access',0,'[]',?,?)",
            vec![now.into(), now.into()],
        )
    }

    pub(crate) fn load(&self) -> Result<AccountRow> {
        let row = self
            .rows(
                "SELECT connected,token,auth_mode,identity,app_id,installation_id,credential_generation,policy,policy_revision,repo_policies_json,warning,updated_at_ms FROM github_cloud_account WHERE id=1 LIMIT 1",
                vec![],
            )?
            .pop();
        let Some(row) = row else {
            return Ok(AccountRow::default());
        };
        Ok(AccountRow {
            connected: row["connected"] == 1,
            token: row["token"].as_str().map(str::to_owned),
            auth_mode: row["auth_mode"].as_str().map(str::to_owned),
            identity: row["identity"].as_str().map(str::to_owned),
            app_id: row["app_id"].as_str().map(str::to_owned),
            installation_id: row["installation_id"].as_str().map(str::to_owned),
            credential_generation: row["credential_generation"].as_u64().unwrap_or_default(),
            policy: row["policy"]
                .as_str()
                .and_then(GithubCloudWritePolicy::parse)
                .unwrap_or_default(),
            policy_revision: row["policy_revision"].as_u64().unwrap_or_default(),
            repo_policies: row["repo_policies_json"]
                .as_str()
                .map(decode_repo_policies)
                .unwrap_or_default(),
            warning: row["warning"].as_str().map(str::to_owned),
            updated_at_ms: row["updated_at_ms"].as_u64().unwrap_or_default(),
        })
    }

    pub(crate) fn view(&self) -> Result<GithubCloudAccountView> {
        Ok(self.load()?.view())
    }

    pub(crate) fn save_connected(&self, record: ConnectRecord<'_>) -> Result<AccountRow> {
        self.ensure_row(record.now)?;
        let changed = self.rows(
            "UPDATE github_cloud_account SET connected=1,token=?,auth_mode=?,identity=?,app_id=?,installation_id=?,credential_generation=credential_generation+1,warning=NULL,updated_at_ms=?,disconnected_at_ms=NULL WHERE id=1 AND credential_generation=? AND policy_revision=? RETURNING id",
            vec![
                record.token.into(),
                record.auth_mode.into(),
                record.identity.into(),
                record.app_id.into(),
                record.installation_id.into(),
                record.now.into(),
                (record.expected_generation as i64).into(),
                (record.expected_policy_revision as i64).into(),
            ],
        )?;
        if changed.is_empty() {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub account changed. Refresh settings and retry.",
            ));
        }
        self.load()
    }

    pub(crate) fn disconnect(
        &self,
        expected_generation: u64,
        expected_policy_revision: u64,
        warning: Option<&str>,
        now: i64,
    ) -> Result<AccountRow> {
        self.ensure_row(now)?;
        let changed = self.rows(
            "UPDATE github_cloud_account SET connected=0,token=NULL,auth_mode=NULL,identity=NULL,app_id=NULL,installation_id=NULL,credential_generation=credential_generation+1,warning=?,updated_at_ms=?,disconnected_at_ms=? WHERE id=1 AND credential_generation=? AND policy_revision=? RETURNING id",
            vec![
                warning.into(),
                now.into(),
                now.into(),
                (expected_generation as i64).into(),
                (expected_policy_revision as i64).into(),
            ],
        )?;
        if changed.is_empty() {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub account changed. Refresh settings and retry.",
            ));
        }
        self.load()
    }

    pub(crate) fn reset(
        &self,
        expected_generation: u64,
        expected_policy_revision: u64,
        now: i64,
    ) -> Result<AccountRow> {
        self.ensure_row(now)?;
        let changed = self.rows(
            "UPDATE github_cloud_account SET connected=0,token=NULL,auth_mode=NULL,identity=NULL,app_id=NULL,installation_id=NULL,credential_generation=credential_generation+1,policy='full_access',policy_revision=policy_revision+1,repo_policies_json='[]',warning=?,updated_at_ms=?,disconnected_at_ms=? WHERE id=1 AND credential_generation=? AND policy_revision=? RETURNING id",
            vec![
                "Cloud GitHub was reset. Connect an account in Cloud settings.".into(),
                now.into(),
                now.into(),
                (expected_generation as i64).into(),
                (expected_policy_revision as i64).into(),
            ],
        )?;
        if changed.is_empty() {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub account changed. Refresh settings and retry.",
            ));
        }
        self.load()
    }

    pub(crate) fn set_policy(&self, update: PolicyUpdate<'_>) -> Result<AccountRow> {
        self.ensure_row(update.now)?;
        let current = self.load()?;
        if current.policy_revision != update.expected_policy_revision
            || update
                .expected_generation
                .is_some_and(|value| value != current.credential_generation)
        {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub policy changed. Refresh settings and retry.",
            ));
        }
        let policies = match update.repo_policies {
            Some(items) => encode_repo_policies(items)?,
            None => encode_repo_policies(&current.repo_policies)?,
        };
        let changed = self.rows(
            "UPDATE github_cloud_account SET policy=?,repo_policies_json=?,policy_revision=policy_revision+1,updated_at_ms=? WHERE id=1 AND credential_generation=? AND policy_revision=? RETURNING id",
            vec![
                update.policy.as_str().into(),
                policies.into(),
                update.now.into(),
                (current.credential_generation as i64).into(),
                (current.policy_revision as i64).into(),
            ],
        )?;
        if changed.is_empty() {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub policy changed. Refresh settings and retry.",
            ));
        }
        self.load()
    }

    pub(crate) fn set_repo_policy(
        &self,
        repo_policy: GithubCloudRepoPolicy,
        expected_generation: Option<u64>,
        expected_policy_revision: u64,
        now: i64,
    ) -> Result<AccountRow> {
        let current = self.load()?;
        let mut policies = current.repo_policies.clone();
        policies.retain(|item| {
            !(item.owner.eq_ignore_ascii_case(&repo_policy.owner)
                && item.repo.eq_ignore_ascii_case(&repo_policy.repo))
        });
        policies.push(repo_policy);
        policies.sort_by(|left, right| {
            left.owner
                .to_ascii_lowercase()
                .cmp(&right.owner.to_ascii_lowercase())
                .then_with(|| left.repo.to_ascii_lowercase().cmp(&right.repo.to_ascii_lowercase()))
        });
        self.set_policy(PolicyUpdate {
            policy: current.policy,
            repo_policies: Some(&policies),
            expected_generation,
            expected_policy_revision,
            now,
        })
    }

    pub(crate) fn delete_repo_policy(&self, delete: DeleteRepoPolicy<'_>) -> Result<AccountRow> {
        let current = self.load()?;
        let mut policies = current.repo_policies.clone();
        policies.retain(|item| {
            !(item.owner.eq_ignore_ascii_case(delete.owner)
                && item.repo.eq_ignore_ascii_case(delete.repo))
        });
        self.set_policy(PolicyUpdate {
            policy: current.policy,
            repo_policies: Some(&policies),
            expected_generation: delete.expected_generation,
            expected_policy_revision: delete.expected_policy_revision,
            now: delete.now,
        })
    }

    pub(crate) fn filtered_api_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        headers
            .iter()
            .filter_map(|(name, value)| {
                let lower = name.to_ascii_lowercase();
                matches!(
                    lower.as_str(),
                    "content-type" | "etag" | "link" | "x-ratelimit-remaining" | "x-ratelimit-reset"
                )
                .then(|| (lower, value.clone()))
            })
            .collect()
    }
}
