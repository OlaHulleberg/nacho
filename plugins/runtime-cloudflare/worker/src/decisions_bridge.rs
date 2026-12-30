use std::collections::BTreeMap;
use std::sync::Mutex;

use nacho_contracts::decision::{DecisionStatus, ListDecisionsReq, ListDecisionsRes};
use nacho_contracts::services;
use nacho_contracts::topics;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde_json::{Value, json};
use worker::{Env, SqlStorage};

use crate::account;

const PLUGIN_ID: &str = "nacho.cf.decisions-bridge";
const VERSION: &str = "0.1.0";

pub(crate) struct DecisionsBridgePlugin {
    env: Env,
    sql: SqlStorage,
    ctx: Mutex<Option<Context>>,
    revisions: Mutex<BTreeMap<String, u64>>,
}

impl DecisionsBridgePlugin {
    pub(crate) fn new(env: Env, sql: SqlStorage) -> Self {
        Self {
            env,
            sql,
            ctx: Mutex::new(None),
            revisions: Mutex::new(BTreeMap::new()),
        }
    }
}

const DIRTY_TABLE: &str = "CREATE TABLE IF NOT EXISTS decision_publish_dirty (root_session_id TEXT PRIMARY KEY, revision INTEGER NOT NULL, has_pending INTEGER NOT NULL)";

fn ensure_dirty_table(sql: &SqlStorage) -> Result<(), KernelError> {
    sql.exec(DIRTY_TABLE, Vec::new())
        .map_err(|_| KernelError::plugin("decisions_bridge", "Failed to prepare decision publication state."))?;
    Ok(())
}

fn save_dirty(sql: &SqlStorage, root: &str, revision: u64, has_pending: bool) {
    let _ = ensure_dirty_table(sql);
    let _ = sql.exec(
        "INSERT INTO decision_publish_dirty(root_session_id,revision,has_pending) VALUES(?,?,?) ON CONFLICT(root_session_id) DO UPDATE SET revision=excluded.revision,has_pending=excluded.has_pending",
        vec![root.into(), (revision as i64).into(), i64::from(has_pending).into()],
    );
}

fn clear_dirty(sql: &SqlStorage, root: &str) {
    let _ = ensure_dirty_table(sql);
    let _ = sql.exec(
        "DELETE FROM decision_publish_dirty WHERE root_session_id=?",
        vec![root.into()],
    );
}

fn load_dirty(sql: &SqlStorage) -> Vec<(String, u64, bool)> {
    let Ok(()) = ensure_dirty_table(sql) else {
        return Vec::new();
    };
    let rows: Vec<Value> = match sql
        .exec(
            "SELECT root_session_id,revision,has_pending FROM decision_publish_dirty ORDER BY root_session_id",
            Vec::new(),
        )
        .and_then(|cursor| cursor.to_array())
    {
        Ok(rows) => rows,
        Err(_) => return Vec::new(),
    };
    rows.into_iter()
        .filter_map(|row: Value| {
            let root = row["root_session_id"].as_str()?.to_owned();
            let revision = row["revision"].as_u64()?;
            Some((root, revision, row["has_pending"].as_u64()? == 1))
        })
        .collect()
}

fn now_ms() -> u64 {
    js_sys::Date::now().max(0.0) as u64
}

fn next_revision(revisions: &Mutex<BTreeMap<String, u64>>, root: &str) -> u64 {
    let mut guard = revisions
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let last = guard.get(root).copied().unwrap_or_default();
    let revision = now_ms().max(last.saturating_add(1));
    guard.insert(root.to_owned(), revision);
    revision
}

fn root_for_record(record: &nacho_contracts::decision::DecisionRecord) -> String {
    let root = record.request.root_session_id.trim();
    if root.is_empty() {
        record.request.session_id.clone()
    } else {
        root.to_owned()
    }
}

fn pending(record: &nacho_contracts::decision::DecisionRecord, now: u64) -> bool {
    matches!(
        record.status,
        DecisionStatus::Pending | DecisionStatus::Dispatching
    ) && !record.expires_at_ms.is_some_and(|expires| now > expires)
}

async fn list_decisions(
    ctx: &Context,
    session_id: Option<&str>,
    include_resolved: bool,
) -> Result<ListDecisionsRes, KernelError> {
    let request = ListDecisionsReq {
        session_id: session_id.map(str::to_owned),
        include_resolved,
    };
    let payload = Payload::json(&request)?;
    ctx.call_service(services::DECISIONS, "list", payload)
        .await?
        .parse_json()
}

async fn deliver_publish(
    env: &Env,
    sql: &SqlStorage,
    root: &str,
    revision: u64,
    has_pending: bool,
) -> bool {
    let caller = crate::worker_app::turns::session_meta(sql, root);
    let body = json!({
        "root_session_id": root,
        "revision": revision,
        "has_pending": has_pending
    });
    matches!(
        account::edge::scoped(env, "/internal/decisions/publish", None, &body, caller.as_ref()).await,
        Ok(value) if value.get("ok").and_then(Value::as_bool) == Some(true)
    )
}

async fn publish(
    env: &Env,
    sql: &SqlStorage,
    revisions: &Mutex<BTreeMap<String, u64>>,
    root: &str,
    has_pending: bool,
) {
    if root.trim().is_empty() {
        return;
    }
    let revision = next_revision(revisions, root);
    if deliver_publish(env, sql, root, revision, has_pending).await {
        clear_dirty(sql, root);
    } else {
        save_dirty(sql, root, revision, has_pending);
    }
}


pub(crate) async fn delete_root(env: &Env, root: &str) {
    if root.trim().is_empty() {
        return;
    }
    let body = json!({"root_session_id": root});
    let _ = account::edge::internal(env, "/internal/decisions/delete", None, &body).await;
}

impl DecisionsBridgePlugin {
    async fn retry_dirty(&self) {
        for (root, revision, has_pending) in load_dirty(&self.sql) {
            if deliver_publish(&self.env, &self.sql, &root, revision, has_pending).await {
                clear_dirty(&self.sql, &root);
            }
        }
    }

    async fn refresh_root(
        &self,
        ctx: &Context,
        root: &str,
        has_pending_override: Option<bool>,
    ) {
        let has_pending = match has_pending_override {
            Some(value) => value,
            None => match list_decisions(ctx, Some(root), false).await {
                Ok(listed) => !listed.decisions.is_empty(),
                Err(_) => return,
            },
        };
        publish(&self.env, &self.sql, &self.revisions, root, has_pending).await;
    }

    async fn reconcile(&self, ctx: &Context) {
        self.retry_dirty().await;
        let Ok(listed) = list_decisions(ctx, None, true).await else {
            return;
        };
        let now = now_ms();
        let mut roots: BTreeMap<String, bool> = BTreeMap::new();
        for record in listed.decisions {
            let root = root_for_record(&record);
            if root.trim().is_empty() {
                continue;
            }
            let entry = roots.entry(root).or_insert(false);
            *entry |= pending(&record, now);
        }
        for (root, has_pending) in roots {
            publish(&self.env, &self.sql, &self.revisions, &root, has_pending).await;
        }
    }
}

impl PluginInstance for DecisionsBridgePlugin {
    fn describe(&self) -> Manifest {
        Manifest {
            id: PLUGIN_ID.to_owned(),
            version: VERSION.to_owned(),
            provides: Vec::new(),
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.subscribe(topics::DECISIONS_UPDATED)?;
            *self.ctx.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ctx.clone());
            self.reconcile(&ctx).await;
            Ok(())
        })
    }

    fn on_event<'a>(
        &'a self,
        topic: &'a str,
        payload: Payload,
    ) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            if topic != topics::DECISIONS_UPDATED {
                return Ok(());
            }
            let Ok(value) = payload.parse_json::<Value>() else {
                return Ok(());
            };
            let Some(root) = value
                .get("root_session_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|root| !root.is_empty())
            else {
                return Ok(());
            };
            let ctx = self
                .ctx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(ctx) = ctx {
                self.retry_dirty().await;
                self.refresh_root(&ctx, root, None).await;
            }
            Ok(())
        })
    }
}
