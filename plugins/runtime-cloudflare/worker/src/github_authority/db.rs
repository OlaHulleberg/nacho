use std::collections::BTreeMap;

use nacho_contracts::github::{
    GithubAuthMode, GithubCloudAccountView, GithubCloudDeviceFlowView, GithubCloudRepoPolicy,
    GithubCloudWritePolicy, GithubGitIdentity,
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
    pub refresh_token: Option<&'a str>,
    pub token_expires_at_ms: Option<u64>,
    pub refresh_token_expires_at_ms: Option<u64>,
    pub auth_mode: &'a str,
    pub identity: &'a str,
    pub identity_id: Option<u64>,
    pub identity_name: Option<&'a str>,
    pub identity_email: Option<&'a str>,
    pub app_id: Option<&'a str>,
    pub installation_id: Option<&'a str>,
    pub warning: Option<&'a str>,
    pub expected_generation: u64,
    pub expected_policy_revision: u64,
    pub now: i64,
}

pub(crate) struct DeviceFlowRecord<'a> {
    pub device_code: &'a str,
    pub user_code: &'a str,
    pub verification_uri: &'a str,
    pub expires_at_ms: u64,
    pub interval_secs: u64,
    pub last_poll_ms: u64,
    pub now: i64,
}

pub(crate) struct RefreshRecord<'a> {
    pub old_token: &'a str,
    pub new_token: &'a str,
    pub refresh_token: Option<&'a str>,
    pub token_expires_at_ms: Option<u64>,
    pub refresh_token_expires_at_ms: Option<u64>,
    pub now: i64,
}

pub(crate) struct DeviceFlowRow {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_at_ms: u64,
}

impl DeviceFlowRow {
    pub(crate) fn view(&self) -> GithubCloudDeviceFlowView {
        GithubCloudDeviceFlowView {
            user_code: self.user_code.clone(),
            verification_uri: self.verification_uri.clone(),
            expires_at_ms: self.expires_at_ms,
        }
    }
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

#[allow(dead_code)]
pub(crate) struct IdentityUpdate<'a> {
    pub git_name: Option<&'a str>,
    pub git_email: Option<&'a str>,
    pub expected_generation: Option<u64>,
    pub expected_git_identity_revision: u64,
    pub now: i64,
}

pub(crate) struct CoauthorUpdate {
    pub coauthor_commits: bool,
    pub expected_generation: Option<u64>,
    pub expected_policy_revision: u64,
    pub expected_git_identity_revision: u64,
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
    pub refresh_token: Option<String>,
    pub token_expires_at_ms: Option<u64>,
    pub refresh_token_expires_at_ms: Option<u64>,
    pub auth_mode: Option<String>,
    pub identity: Option<String>,
    pub identity_id: Option<u64>,
    pub identity_name: Option<String>,
    pub identity_email: Option<String>,
    pub app_id: Option<String>,
    pub installation_id: Option<String>,
    pub credential_generation: u64,
    pub policy: GithubCloudWritePolicy,
    pub policy_revision: u64,
    pub git_name_override: Option<String>,
    pub git_email_override: Option<String>,
    pub git_identity_revision: u64,
    pub coauthor_commits: bool,
    pub repo_policies: Vec<GithubCloudRepoPolicy>,
    pub warning: Option<String>,
    pub updated_at_ms: u64,
    pub device_flow: Option<GithubCloudDeviceFlowView>,
}

impl Default for AccountRow {
    fn default() -> Self {
        Self {
            connected: false,
            token: None,
            refresh_token: None,
            token_expires_at_ms: None,
            refresh_token_expires_at_ms: None,
            auth_mode: None,
            identity: None,
            identity_id: None,
            identity_name: None,
            identity_email: None,
            app_id: None,
            installation_id: None,
            credential_generation: 0,
            policy: GithubCloudWritePolicy::FullAccess,
            policy_revision: 0,
            git_name_override: None,
            git_email_override: None,
            git_identity_revision: 0,
            coauthor_commits: true,
            repo_policies: Vec::new(),
            warning: None,
            updated_at_ms: 0,
            device_flow: None,
        }
    }
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|item| !item.is_empty())
}

impl AccountRow {
    pub(crate) fn default_git_identity(&self) -> GithubGitIdentity {
        let Some(login) = non_empty(self.identity.as_deref()) else {
            return GithubGitIdentity {
                name: "Nacho".to_owned(),
                email: "nacho@local".to_owned(),
            };
        };
        let name = non_empty(self.identity_name.as_deref())
            .unwrap_or(login)
            .to_owned();
        let email = match non_empty(self.identity_email.as_deref()) {
            Some(email) => email.to_owned(),
            None => match self.identity_id {
                Some(id) => format!("{id}+{login}@users.noreply.github.com"),
                None => format!("{login}@users.noreply.github.com"),
            },
        };
        GithubGitIdentity { name, email }
    }

    pub(crate) fn git_identity(&self) -> GithubGitIdentity {
        let default = self.default_git_identity();
        GithubGitIdentity {
            name: non_empty(self.git_name_override.as_deref())
                .unwrap_or(&default.name)
                .to_owned(),
            email: non_empty(self.git_email_override.as_deref())
                .unwrap_or(&default.email)
                .to_owned(),
        }
    }

    pub(crate) fn view(&self) -> GithubCloudAccountView {
        let git_identity = self.git_identity();
        GithubCloudAccountView {
            connected: self.connected,
            auth_mode: parse_auth_mode(self.auth_mode.as_deref()),
            account: self.identity.clone(),
            app_id: self.app_id.clone(),
            installation_id: self.installation_id.clone(),
            credential_generation: self.credential_generation,
            policy: self.policy,
            policy_revision: self.policy_revision,
            git_identity,
            git_name_override: non_empty(self.git_name_override.as_deref()).map(str::to_owned),
            git_email_override: non_empty(self.git_email_override.as_deref()).map(str::to_owned),
            git_identity_revision: self.git_identity_revision,
            coauthor_commits: self.coauthor_commits,
            warning: self.warning.clone(),
            capability_version: CAPABILITY_VERSION,
            updated_at_ms: (self.updated_at_ms > 0).then_some(self.updated_at_ms),
            repo_policies: self.repo_policies.clone(),
            device_flow: self.device_flow.clone(),
        }
    }
}

fn parse_auth_mode(raw: Option<&str>) -> Option<GithubAuthMode> {
    match raw {
        Some("token") => Some(GithubAuthMode::Token),
        Some("app_installation") => Some(GithubAuthMode::AppInstallation),
        Some("app_user") => Some(GithubAuthMode::AppUser),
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
        self.migrate()?;
        self.migrate_policy()
    }

    fn migrate_policy(&self) -> Result<()> {
        use nacho_contracts::permissions::{Grants, PermissionValue, ZONES_NAMESPACE, ZoneGrants};
        crate::storage_do::ensure_tables(&self.0).map_err(|_| storage_failure())?;
        let mut root = crate::storage_do::read_kv::<ZoneGrants>(&self.0, ZONES_NAMESPACE, "root")
            .map_err(|_| storage_failure())?
            .unwrap_or_else(|| ZoneGrants {
                inbound_grants: Default::default(),
                zone_id: "root".into(),
                named: true,
                label: "Root".into(),
                parent_zone_id: None,
                grants: Grants::new(),
                revision: 0,
            });
        if !root.grants.contains_key("github.access") {
            let policy = self.load()?.policy;
            root.grants.insert(
                "github.access".into(),
                PermissionValue::Enum(policy.as_str().into()),
            );
            root.revision = root.revision.saturating_add(1);
            crate::storage_do::write_rows(
                &self.0,
                &[(ZONES_NAMESPACE, "root", serde_json::json!(root))],
            )
            .map_err(|_| storage_failure())?;
        }
        Ok(())
    }

    pub(super) fn rows(&self, sql: &str, params: Vec<Param>) -> Result<Vec<Value>> {
        self.0
            .exec(sql, params)
            .and_then(|cursor| cursor.to_array())
            .map_err(|_| storage_failure())
    }

    pub(super) fn exec(&self, sql: &str, params: Vec<Param>) -> Result<()> {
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
        drop(conn);
        self.migrate()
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

    pub(super) fn exec(&self, sql: &str, params: Vec<Value>) -> Result<()> {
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
    fn migrate(&self) -> Result<()> {
        let columns = self.rows("PRAGMA table_info(github_cloud_account)", Vec::new())?;
        let names: Vec<&str> = columns
            .iter()
            .filter_map(|row| row["name"].as_str())
            .collect();
        for (name, ddl) in [
            (
                "refresh_token",
                "ALTER TABLE github_cloud_account ADD COLUMN refresh_token TEXT",
            ),
            (
                "token_expires_at_ms",
                "ALTER TABLE github_cloud_account ADD COLUMN token_expires_at_ms INTEGER",
            ),
            (
                "refresh_token_expires_at_ms",
                "ALTER TABLE github_cloud_account ADD COLUMN refresh_token_expires_at_ms INTEGER",
            ),
            (
                "identity_id",
                "ALTER TABLE github_cloud_account ADD COLUMN identity_id INTEGER",
            ),
            (
                "identity_name",
                "ALTER TABLE github_cloud_account ADD COLUMN identity_name TEXT",
            ),
            (
                "identity_email",
                "ALTER TABLE github_cloud_account ADD COLUMN identity_email TEXT",
            ),
            (
                "git_name_override",
                "ALTER TABLE github_cloud_account ADD COLUMN git_name_override TEXT",
            ),
            (
                "git_email_override",
                "ALTER TABLE github_cloud_account ADD COLUMN git_email_override TEXT",
            ),
            (
                "git_identity_revision",
                "ALTER TABLE github_cloud_account ADD COLUMN git_identity_revision INTEGER NOT NULL DEFAULT 0",
            ),
            (
                "coauthor_commits",
                "ALTER TABLE github_cloud_account ADD COLUMN coauthor_commits INTEGER NOT NULL DEFAULT 1",
            ),
        ] {
            if !names.contains(&name) {
                self.exec(ddl, Vec::new())?;
            }
        }
        Ok(())
    }

    pub(crate) fn ensure_row(&self, now: i64) -> Result<()> {
        self.exec(
            "INSERT OR IGNORE INTO github_cloud_account(id,connected,credential_generation,policy,policy_revision,repo_policies_json,created_at_ms,updated_at_ms) VALUES(1,0,0,'full_access',0,'[]',?,?)",
            vec![now.into(), now.into()],
        )
    }

    pub(crate) fn load(&self) -> Result<AccountRow> {
        let row = self
            .rows(
                "SELECT connected,token,refresh_token,token_expires_at_ms,refresh_token_expires_at_ms,auth_mode,identity,identity_id,identity_name,identity_email,app_id,installation_id,credential_generation,policy,policy_revision,git_name_override,git_email_override,git_identity_revision,coauthor_commits,repo_policies_json,warning,updated_at_ms FROM github_cloud_account WHERE id=1 LIMIT 1",
                vec![],
            )?
            .pop();
        let Some(row) = row else {
            return Ok(AccountRow {
                device_flow: self.load_device_flow()?.map(|flow| flow.view()),
                ..AccountRow::default()
            });
        };
        Ok(AccountRow {
            connected: row["connected"] == 1,
            token: row["token"].as_str().map(str::to_owned),
            refresh_token: row["refresh_token"].as_str().map(str::to_owned),
            token_expires_at_ms: row["token_expires_at_ms"].as_u64(),
            refresh_token_expires_at_ms: row["refresh_token_expires_at_ms"].as_u64(),
            auth_mode: row["auth_mode"].as_str().map(str::to_owned),
            identity: row["identity"].as_str().map(str::to_owned),
            identity_id: row["identity_id"].as_u64(),
            identity_name: row["identity_name"].as_str().map(str::to_owned),
            identity_email: row["identity_email"].as_str().map(str::to_owned),
            app_id: row["app_id"].as_str().map(str::to_owned),
            installation_id: row["installation_id"].as_str().map(str::to_owned),
            credential_generation: row["credential_generation"].as_u64().unwrap_or_default(),
            policy: row["policy"]
                .as_str()
                .and_then(GithubCloudWritePolicy::parse)
                .unwrap_or_default(),
            policy_revision: row["policy_revision"].as_u64().unwrap_or_default(),
            git_name_override: row["git_name_override"].as_str().map(str::to_owned),
            git_email_override: row["git_email_override"].as_str().map(str::to_owned),
            git_identity_revision: row["git_identity_revision"].as_u64().unwrap_or_default(),
            coauthor_commits: row["coauthor_commits"].as_u64().unwrap_or(1) != 0,
            repo_policies: row["repo_policies_json"]
                .as_str()
                .map(decode_repo_policies)
                .unwrap_or_default(),
            warning: row["warning"].as_str().map(str::to_owned),
            updated_at_ms: row["updated_at_ms"].as_u64().unwrap_or_default(),
            device_flow: self.load_device_flow()?.map(|flow| flow.view()),
        })
    }

    pub(crate) fn view(&self) -> Result<GithubCloudAccountView> {
        Ok(self.load()?.view())
    }

    pub(crate) fn save_device_flow(&self, record: DeviceFlowRecord<'_>) -> Result<()> {
        self.exec(
            "INSERT INTO github_cloud_device_flow(id,device_code,user_code,verification_uri,expires_at_ms,interval_secs,last_poll_ms,created_at_ms) VALUES(1,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET device_code=excluded.device_code,user_code=excluded.user_code,verification_uri=excluded.verification_uri,expires_at_ms=excluded.expires_at_ms,interval_secs=excluded.interval_secs,last_poll_ms=excluded.last_poll_ms,created_at_ms=excluded.created_at_ms",
            vec![
                record.device_code.into(),
                record.user_code.into(),
                record.verification_uri.into(),
                (record.expires_at_ms as i64).into(),
                (record.interval_secs as i64).into(),
                (record.last_poll_ms as i64).into(),
                record.now.into(),
            ],
        )
    }

    pub(crate) fn load_device_flow(&self) -> Result<Option<DeviceFlowRow>> {
        let row = self
            .rows(
                "SELECT device_code,user_code,verification_uri,expires_at_ms FROM github_cloud_device_flow WHERE id=1 LIMIT 1",
                vec![],
            )?
            .pop();
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(DeviceFlowRow {
            device_code: row["device_code"].as_str().unwrap_or_default().to_owned(),
            user_code: row["user_code"].as_str().unwrap_or_default().to_owned(),
            verification_uri: row["verification_uri"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            expires_at_ms: row["expires_at_ms"].as_u64().unwrap_or_default(),
        }))
    }

    pub(crate) fn clear_device_flow(&self) -> Result<()> {
        self.exec("DELETE FROM github_cloud_device_flow WHERE id=1", vec![])
    }

    pub(crate) fn save_connected(&self, record: ConnectRecord<'_>) -> Result<AccountRow> {
        self.ensure_row(record.now)?;
        let current = self.load()?;
        let same_account = current
            .identity
            .as_deref()
            .is_some_and(|login| login.eq_ignore_ascii_case(record.identity));
        let git_name_override = same_account
            .then_some(current.git_name_override.as_deref())
            .flatten();
        let git_email_override = same_account
            .then_some(current.git_email_override.as_deref())
            .flatten();
        let coauthor_commits = !same_account || current.coauthor_commits;
        let changed = self.rows(
            "UPDATE github_cloud_account SET connected=1,token=?,refresh_token=?,token_expires_at_ms=?,refresh_token_expires_at_ms=?,auth_mode=?,identity=?,identity_id=?,identity_name=?,identity_email=?,app_id=?,installation_id=?,credential_generation=credential_generation+1,git_name_override=?,git_email_override=?,git_identity_revision=git_identity_revision+1,coauthor_commits=?,warning=?,updated_at_ms=?,disconnected_at_ms=NULL WHERE id=1 AND credential_generation=? AND policy_revision=? RETURNING id",
            vec![
                record.token.into(),
                record.refresh_token.into(),
                record.token_expires_at_ms.map(|value| value as i64).into(),
                record.refresh_token_expires_at_ms.map(|value| value as i64).into(),
                record.auth_mode.into(),
                record.identity.into(),
                record.identity_id.map(|value| value as i64).into(),
                record.identity_name.into(),
                record.identity_email.into(),
                record.app_id.into(),
                record.installation_id.into(),
                git_name_override.into(),
                git_email_override.into(),
                i64::from(coauthor_commits).into(),
                record.warning.into(),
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
        self.clear_device_flow()?;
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
            "UPDATE github_cloud_account SET connected=0,token=NULL,refresh_token=NULL,token_expires_at_ms=NULL,refresh_token_expires_at_ms=NULL,auth_mode=NULL,identity=NULL,identity_id=NULL,identity_name=NULL,identity_email=NULL,app_id=NULL,installation_id=NULL,credential_generation=credential_generation+1,git_identity_revision=git_identity_revision+1,warning=?,updated_at_ms=?,disconnected_at_ms=? WHERE id=1 AND credential_generation=? AND policy_revision=? RETURNING id",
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
        self.clear_device_flow()?;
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
            "UPDATE github_cloud_account SET connected=0,token=NULL,refresh_token=NULL,token_expires_at_ms=NULL,refresh_token_expires_at_ms=NULL,auth_mode=NULL,identity=NULL,identity_id=NULL,identity_name=NULL,identity_email=NULL,app_id=NULL,installation_id=NULL,credential_generation=credential_generation+1,policy='full_access',policy_revision=policy_revision+1,git_name_override=NULL,git_email_override=NULL,git_identity_revision=git_identity_revision+1,coauthor_commits=1,repo_policies_json='[]',warning=?,updated_at_ms=?,disconnected_at_ms=? WHERE id=1 AND credential_generation=? AND policy_revision=? RETURNING id",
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
        self.clear_device_flow()?;
        self.load()
    }

    pub(crate) fn update_refreshed_token(&self, record: RefreshRecord<'_>) -> Result<AccountRow> {
        let _ = self.rows(
            "UPDATE github_cloud_account SET token=?,refresh_token=?,token_expires_at_ms=?,refresh_token_expires_at_ms=?,updated_at_ms=? WHERE id=1 AND token=? RETURNING id",
            vec![
                record.new_token.into(),
                record.refresh_token.into(),
                record.token_expires_at_ms.map(|value| value as i64).into(),
                record
                    .refresh_token_expires_at_ms
                    .map(|value| value as i64)
                    .into(),
                record.now.into(),
                record.old_token.into(),
            ],
        )?;
        self.load()
    }

    pub(crate) fn update_warning(&self, warning: Option<&str>, now: i64) -> Result<AccountRow> {
        self.ensure_row(now)?;
        let _ = self.rows(
            "UPDATE github_cloud_account SET warning=?,updated_at_ms=? WHERE id=1 RETURNING id",
            vec![warning.into(), now.into()],
        )?;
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
        #[cfg(target_arch="wasm32")]
        self.rows("UPDATE kv SET value=json_set(value,'$.grants.\"github.access\"',json_object('kind','enum','value',?),'$.revision',json_extract(value,'$.revision')+1) WHERE namespace='permissions_zones' AND key='root'",vec![update.policy.as_str().into()])?;
        self.load()
    }

    #[allow(dead_code)]
    pub(crate) fn set_git_identity(&self, update: IdentityUpdate<'_>) -> Result<AccountRow> {
        self.ensure_row(update.now)?;
        let current = self.load()?;
        if current.git_identity_revision != update.expected_git_identity_revision
            || update
                .expected_generation
                .is_some_and(|value| value != current.credential_generation)
        {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub identity changed. Refresh settings and retry.",
            ));
        }
        let changed = self.rows(
            "UPDATE github_cloud_account SET git_name_override=?,git_email_override=?,git_identity_revision=git_identity_revision+1,updated_at_ms=? WHERE id=1 AND credential_generation=? AND git_identity_revision=? RETURNING id",
            vec![
                update.git_name.into(),
                update.git_email.into(),
                update.now.into(),
                (current.credential_generation as i64).into(),
                (current.git_identity_revision as i64).into(),
            ],
        )?;
        if changed.is_empty() {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub identity changed. Refresh settings and retry.",
            ));
        }
        self.load()
    }

    pub(crate) fn set_coauthor(&self, update: CoauthorUpdate) -> Result<AccountRow> {
        self.ensure_row(update.now)?;
        let current = self.load()?;
        let stale = current.git_identity_revision != update.expected_git_identity_revision
            || current.policy_revision != update.expected_policy_revision
            || update
                .expected_generation
                .is_some_and(|value| value != current.credential_generation);
        if stale {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub settings changed. Refresh settings and retry.",
            ));
        }
        let changed = self.rows(
            "UPDATE github_cloud_account SET coauthor_commits=?,git_identity_revision=git_identity_revision+1,updated_at_ms=? WHERE id=1 AND credential_generation=? AND policy_revision=? AND git_identity_revision=? RETURNING id",
            vec![
                i64::from(update.coauthor_commits).into(),
                update.now.into(),
                (current.credential_generation as i64).into(),
                (current.policy_revision as i64).into(),
                (current.git_identity_revision as i64).into(),
            ],
        )?;
        if changed.is_empty() {
            return Err(AuthorityError::new(
                409,
                "conflict",
                "Cloud GitHub settings changed. Refresh settings and retry.",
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
                    "content-type"
                        | "content-disposition"
                        | "etag"
                        | "link"
                        | "x-ratelimit-remaining"
                        | "x-ratelimit-reset"
                )
                .then(|| (lower, value.clone()))
            })
            .collect()
    }
}
