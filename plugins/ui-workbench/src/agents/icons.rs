use std::collections::BTreeMap;

use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::providers::{ProviderPreset, ProviderStateRes};
use nacho_contracts::services;
use nacho_contracts::session::{CheckpointGetReq, CheckpointGetRes};
use serde_json::Value;

use super::{AgentsView, TASK_LIMIT};
use crate::host::{Host, call_json};

#[derive(Default)]
pub(crate) struct AgentIcons {
    icons: BTreeMap<String, String>,
    targets: BTreeMap<String, String>,
}

impl AgentIcons {
    pub(crate) fn for_session(&self, session_id: &str) -> &str {
        self.icons.get(session_id).map_or("bot", String::as_str)
    }

    pub(crate) fn target_for(&self, session_id: &str) -> Option<&str> {
        self.targets.get(session_id).map(String::as_str)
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
        let assigned = match assignment(view, session_id) {
            Some((id, model)) => Some((id.to_owned(), model.map(str::to_owned))),
            None => checkpoint_assignment(host, session_id).await,
        };
        let Some((id, model)) = assigned else {
            continue;
        };
        let preset = find_preset(&state.providers, &id, model.as_deref());
        if let Some(target) = target_label(preset, Some(&id), model.as_deref()) {
            icons.targets.insert(session_id.to_owned(), target);
        }
        if let Some(icon) = preset.and_then(|preset| harness_icon(preset, engine.as_ref())) {
            icons.icons.insert(session_id.to_owned(), icon.to_owned());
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

pub(crate) fn target_label(
    preset: Option<&ProviderPreset>,
    provider_id: Option<&str>,
    model: Option<&str>,
) -> Option<String> {
    let model_label = model
        .and_then(|model| preset?.model_labels.get(model))
        .map(String::as_str);
    let parts: Vec<_> = [
        model_label.or(model),
        preset.map(|preset| preset.label.as_str()).or(provider_id),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .filter(|part| !part.is_empty())
    .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

async fn checkpoint_assignment<H: Host>(
    host: &H,
    session_id: &str,
) -> Option<(String, Option<String>)> {
    let req = CheckpointGetReq {
        session_id: session_id.to_owned(),
    };
    let response: CheckpointGetRes = call_json(host, services::SESSION, "get_checkpoint", &req)
        .await
        .ok()?;
    let checkpoint = response.checkpoint?;
    let config = &checkpoint["model_config"];
    Some((
        config["provider"].as_str()?.to_owned(),
        config["model"].as_str().map(str::to_owned),
    ))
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
