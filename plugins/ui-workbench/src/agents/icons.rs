use std::collections::BTreeMap;

use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::providers::{ProviderPreset, ProviderStateRes};
use nacho_contracts::services;
use nacho_contracts::session::{CheckpointGetReq, CheckpointGetRes};
use serde_json::Value;

use super::{AgentsView, TASK_LIMIT};
use crate::host::{Host, call_json};

#[derive(Default)]
pub(crate) struct AgentIcons(BTreeMap<String, String>);

impl AgentIcons {
    pub(crate) fn for_session(&self, session_id: &str) -> &str {
        self.0.get(session_id).map_or("bot", String::as_str)
    }
}

pub(super) async fn load<H: Host>(host: &H, view: &AgentsView, detailed: bool) -> AgentIcons {
    let mut icons = AgentIcons::default();
    let ids = visible_agents(view, detailed);
    if ids.is_empty() {
        return icons;
    }
    let Ok(state) =
        call_json::<_, _, ProviderStateRes>(host, services::PROVIDERS, "get_state", &Value::Null)
            .await
    else {
        return icons;
    };
    let engine =
        call_json::<_, _, AgentEngineDescriptor>(host, services::LOOP, "describe", &Value::Null)
            .await
            .ok();
    for session_id in ids {
        let preset = match assignment(view, session_id) {
            Some((id, model)) => find_preset(&state.providers, id, model),
            None => checkpoint_preset(host, session_id, &state.providers).await,
        };
        if let Some(icon) = preset.and_then(|preset| harness_icon(preset, engine.as_ref())) {
            icons.0.insert(session_id.to_owned(), icon.to_owned());
        }
    }
    icons
}

fn visible_agents(view: &AgentsView, detailed: bool) -> Vec<&str> {
    let mut ids = Vec::new();
    let lineage = view
        .lineage
        .running
        .iter()
        .chain(&view.lineage.previous)
        .filter(|entry| entry.session.is_subagent() || entry.session.title.starts_with('@'))
        .map(|entry| entry.session.id.as_str());
    ids.extend(lineage);
    if detailed || !view.lineage.has_any() {
        let tasks = view
            .tasks
            .iter()
            .take(TASK_LIMIT)
            .map(|task| task.child_session_id.as_str());
        let members = view
            .board
            .iter()
            .flat_map(|board| &board.members)
            .map(|m| m.session_id.as_str());
        for id in tasks.chain(members) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

fn assignment<'a>(view: &'a AgentsView, session_id: &str) -> Option<(&'a str, Option<&'a str>)> {
    if let Some(task) = view
        .lineage
        .running
        .iter()
        .chain(&view.lineage.previous)
        .filter_map(|entry| entry.task.as_ref())
        .find(|task| task.child_session_id == session_id)
        && let Some(id) = task.provider_id.as_deref().filter(|s| !s.is_empty())
    {
        return Some((id, task.model.as_deref()));
    }
    let task = view
        .tasks
        .iter()
        .find(|task| task.child_session_id == session_id);
    if let Some(task) = task
        && let Some(id) = task.provider_id.as_deref().filter(|s| !s.is_empty())
    {
        return Some((id, task.model.as_deref()));
    }
    let member = view
        .board
        .as_ref()?
        .members
        .iter()
        .find(|m| m.session_id == session_id)?;
    Some((
        member.provider_id.as_deref().filter(|s| !s.is_empty())?,
        member.model.as_deref(),
    ))
}

async fn checkpoint_preset<'a, H: Host>(
    host: &H,
    session_id: &str,
    providers: &'a [ProviderPreset],
) -> Option<&'a ProviderPreset> {
    let req = CheckpointGetReq {
        session_id: session_id.to_owned(),
    };
    let response: CheckpointGetRes = call_json(host, services::SESSION, "get_checkpoint", &req)
        .await
        .ok()?;
    let checkpoint = response.checkpoint?;
    let config = &checkpoint["model_config"];
    find_preset(
        providers,
        config["provider"].as_str()?,
        config["model"].as_str(),
    )
}

fn find_preset<'a>(
    providers: &'a [ProviderPreset],
    id: &str,
    model: Option<&str>,
) -> Option<&'a ProviderPreset> {
    if let Some(exact) = providers.iter().find(|p| p.id == id) {
        return Some(exact);
    }
    let mut matches = providers.iter().filter(|p| p.protocol == id);
    let first = matches.next()?;
    if matches.next().is_none() {
        return Some(first);
    }
    let model = model?;
    providers
        .iter()
        .find(|p| p.protocol == id && p.models.iter().any(|m| m == model))
}

fn harness_icon<'a>(
    preset: &'a ProviderPreset,
    engine: Option<&'a AgentEngineDescriptor>,
) -> Option<&'a str> {
    preset
        .icon
        .as_deref()
        .filter(|icon| !icon.trim().is_empty())
        .or_else(|| (preset.service != services::ACP_REMOTE).then(|| engine.map(|e| e.icon.as_str())).flatten())
}
