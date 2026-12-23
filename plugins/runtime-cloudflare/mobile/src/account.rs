use crate::{Client, Result, Thread, http};
use nacho_contracts::{llm::ModelConfig, providers::ResolveModelReq, session::SessionKind};
use reqwest::Method;
use serde::Deserialize;
use std::collections::HashSet;

mod catalog;
mod harnesses;

#[derive(Deserialize)]
struct Changes {
    threads: Vec<Row>,
    active_sessions: HashSet<String>,
    config_items: Vec<Item>,
}

#[derive(Deserialize)]
struct Row {
    session_id: String,
    title: String,
    runtime_id: String,
    #[serde(default)]
    kind: SessionKind,
    parent_session_id: Option<String>,
    forked_from_seq: Option<u64>,
    archived: bool,
    deleted: bool,
    updated_at_ms: u64,
    created_at_ms: u64,
    model_json: Option<String>,
}

#[derive(Deserialize)]
struct Item {
    collection: String,
    item_key: String,
    value_json: Option<String>,
}

impl Row {
    fn visible(&self) -> bool {
        let legacy_child = self.kind == SessionKind::Thread
            && self.parent_session_id.is_some()
            && self.forked_from_seq.is_none();
        !self.deleted
            && self.runtime_id == "cloudflare"
            && self.kind != SessionKind::Subagent
            && !legacy_child
            && http::valid_thread(&self.session_id)
    }

    fn selection(&self) -> Option<ResolveModelReq> {
        serde_json::from_str(self.model_json.as_deref()?).ok()
    }
}

async fn changes(client: &Client) -> Result<Changes> {
    let request = client
        .endpoint(Method::GET, "/sync/changes")
        .query(&[("after_rev", 0)]);
    let mut changes: Changes = http::json(request).await?;
    changes.threads.retain(Row::visible);
    changes.threads.sort_by(|a, b| {
        let time = |row: &Row| (row.updated_at_ms.max(row.created_at_ms), row.created_at_ms);
        time(b)
            .cmp(&time(a))
            .then_with(|| b.session_id.cmp(&a.session_id))
    });
    Ok(changes)
}

pub(super) async fn threads(client: &Client) -> Result<Vec<Thread>> {
    let changes = changes(client).await?;
    Ok(changes
        .threads
        .into_iter()
        .map(|row| Thread {
            running: changes.active_sessions.contains(&row.session_id),
            model: row.selection(),
            id: row.session_id,
            title: row.title,
            archived: row.archived,
        })
        .collect())
}

pub(super) async fn models(client: &Client) -> Result<Vec<ModelConfig>> {
    let profile = changes(client).await?;
    let catalog = catalog::Catalog::load(profile.config_items);
    let pool = harnesses::list(client).await;
    let recent = profile.threads.iter().filter_map(Row::selection);
    match pool {
        Ok(harnesses) => Ok(catalog.models(recent, &harnesses)),
        Err(err) => {
            let direct = catalog.models(recent, &Default::default());
            if direct.is_empty() {
                return Err(err);
            }
            Ok(direct)
        }
    }
}
