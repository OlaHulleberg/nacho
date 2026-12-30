use nacho_automations::webhook;
use nacho_contracts::github::GithubCloudWritePolicy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::db::{AuthorityError, Db, Result};
use super::host::AuthorityHost;
use super::service;

mod github;
mod inbox;
pub(crate) use inbox::{Delivery, accept, pull};

#[derive(Deserialize)]
struct Change {
    id: String,
    session: String,
    repository: String,
    events: Vec<String>,
    active: bool,
    delete: bool,
    #[serde(default)]
    action: String,
    expected_generation: u64,
    expected_policy_revision: u64,
    origin: String,
}

#[derive(Serialize, Deserialize)]
struct Hook {
    id: String,
    session: String,
    device: Option<String>,
    repository: String,
    generation: u64,
    route: String,
    secret: String,
    github_id: Option<u64>,
    active: bool,
    busy_until: i64,
}

fn invalid() -> AuthorityError {
    AuthorityError::new(
        400,
        "invalid_hook",
        "Invalid listener or missing public HTTPS Worker origin.",
    )
}

fn conflict() -> AuthorityError {
    AuthorityError::new(
        409,
        "conflict",
        "Listener ownership or GitHub settings changed. Refresh and retry.",
    )
}

fn random_key(bytes: usize) -> Result<String> {
    let mut buffer = vec![0; bytes];
    getrandom::fill(&mut buffer)
        .map_err(|_| AuthorityError::new(503, "entropy", "Cannot provision listener."))?;
    Ok(buffer.iter().map(|b| format!("{b:02x}")).collect())
}

fn validate(db: &Db, change: &Change) -> Result<()> {
    let (owner, repo) = change.repository.split_once('/').ok_or_else(invalid)?;
    let segment = |s: &str| {
        (1..=100).contains(&s.len())
            && !matches!(s, "." | "..")
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    let hostname = change.origin.strip_prefix("https://").ok_or_else(invalid)?;
    if !webhook::valid_session(&change.session)
        || !webhook::valid_id(&change.id)
        || !segment(owner)
        || !segment(repo)
        || hostname.is_empty()
        || hostname.ends_with(".internal")
        || !hostname
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-.:".contains(&b))
        || !(1..=100).contains(&change.events.len())
        || !change
            .events
            .iter()
            .all(|event| webhook::valid_event(event) && event != "ping")
    {
        return Err(invalid());
    }
    let view = db.load()?;
    if !view.connected
        || view.credential_generation != change.expected_generation
        || view.policy_revision != change.expected_policy_revision
    {
        return Err(conflict());
    }
    if !change.cleanup()
        && service::effective_policy(db, owner, repo)?.access == GithubCloudWritePolicy::ReadOnly
    {
        return Err(AuthorityError::new(
            403,
            "read_only",
            "GitHub is read-only for this repository.",
        ));
    }
    Ok(())
}

impl Change {
    fn cleanup(&self) -> bool {
        self.delete || (self.action == "listener_pause" && !self.active)
    }
}

impl Hook {
    fn new(change: &Change, device: Option<String>) -> Result<Self> {
        Ok(Self {
            id: change.id.clone(),
            session: change.session.clone(),
            repository: change.repository.clone(),
            generation: change.expected_generation,
            device,
            route: random_key(16)?,
            secret: random_key(32)?,
            github_id: None,
            active: false,
            busy_until: 0,
        })
    }

    fn load(db: &Db, sql: &str, key: &str) -> Result<Option<Self>> {
        db.rows(sql, vec![key.into()])?
            .first()
            .map(|row| {
                serde_json::from_str(row["record"].as_str().ok_or_else(invalid)?)
                    .map_err(|_| invalid())
            })
            .transpose()
    }

    fn by_id(db: &Db, id: &str) -> Result<Option<Self>> {
        Self::load(db, "SELECT record FROM github_managed_hooks WHERE id=?", id)
    }

    fn save(&self, db: &Db) -> Result<()> {
        let record = serde_json::to_string(self).map_err(|_| invalid())?;
        db.exec(
            "INSERT INTO github_managed_hooks(id,route,record) VALUES(?,?,?)
                 ON CONFLICT(id) DO UPDATE SET record=excluded.record",
            vec![
                self.id.as_str().into(),
                self.route.as_str().into(),
                record.into(),
            ],
        )
    }

    fn remove(&self, db: &Db) -> Result<()> {
        self.clear_inbox(db)?;
        db.exec(
            "DELETE FROM github_managed_hooks WHERE id=?",
            vec![self.id.as_str().into()],
        )
    }

    fn clear_inbox(&self, db: &Db) -> Result<()> {
        db.exec(
            "DELETE FROM github_hook_inbox WHERE hook=?",
            vec![self.id.as_str().into()],
        )
    }
}

async fn authorize_change(host: &impl AuthorityHost, change: &Change) -> Result<()> {
    if !change.cleanup() {
        let grants = service::authorize(host, change.repository.split_once('/'), true).await?;
        if grants.get("github.webhooks")
            != Some(&nacho_contracts::permissions::PermissionValue::Bool(true))
        {
            return Err(AuthorityError::new(
                403,
                "github_disabled",
                "Webhooks disabled",
            ));
        }
    }
    Ok(())
}

pub(crate) async fn sync(
    host: &impl AuthorityHost,
    db: &Db,
    input: Value,
    device: Option<String>,
) -> Result<Value> {
    let change: Change = serde_json::from_value(input).map_err(|_| invalid())?;
    authorize_change(host, &change).await?;
    validate(db, &change)?;
    let existing = Hook::by_id(db, &change.id)?;
    let retry = existing.is_some();
    let mut hook = match existing {
        Some(hook)
            if hook.session == change.session
                && hook.repository == change.repository
                && hook.device == device
                && hook.busy_until <= service::now_ms() =>
        {
            hook
        }
        Some(_) => return Err(conflict()),
        None if change.cleanup() => return Ok(json!({"deleted":true})),
        None => Hook::new(&change, device)?,
    };
    hook.busy_until = service::now_ms() + 60_000;
    hook.save(db)?;
    let outcome = github::sync(host, db, &change, &hook, retry).await;
    if Hook::by_id(db, &hook.id)?.is_none_or(|current| current.busy_until != hook.busy_until) {
        return Err(conflict());
    }
    hook.busy_until = 0;
    match outcome {
        Ok(None) => {
            hook.remove(db)?;
            Ok(json!({"deleted":true}))
        }
        Ok(Some(id)) => {
            if hook.generation != change.expected_generation {
                hook.clear_inbox(db)?;
            }
            hook.github_id = Some(id);
            hook.active = change.active;
            hook.generation = change.expected_generation;
            hook.save(db)?;
            Ok(json!({"hook_id":id, "local":hook.device.is_some()}))
        }
        Err(error) => {
            if !retry && matches!(error.status, 401 | 403 | 404 | 422) {
                hook.remove(db)?;
            } else {
                hook.save(db)?;
            }
            Err(error)
        }
    }
}
