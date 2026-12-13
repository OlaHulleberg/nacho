use std::cmp::Reverse;

use nacho_contracts::providers::{KeySource, ProviderPreset, ProviderStateRes};
use nacho_contracts::services;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host::{Host, HostError, call_json};
use crate::settings::{Mode, Settings};

#[derive(Debug, Clone, Serialize, Deserialize, Eq, PartialEq)]
pub(crate) struct Choice {
    pub provider_id: String,
    pub model: String,
}

impl Choice {
    fn new(provider: &ProviderPreset, model: &str) -> Self {
        Self {
            provider_id: provider.id.clone(),
            model: model.into(),
        }
    }

    pub fn label(&self, state: &ProviderStateRes) -> String {
        let Some(p) = state.providers.iter().find(|p| p.id == self.provider_id) else {
            return self.model.clone();
        };
        let name = p.model_labels.get(&self.model).unwrap_or(&self.model);
        format!("{} · {name}", p.label)
    }
}

pub(crate) async fn load(host: &impl Host) -> Result<ProviderStateRes, HostError> {
    call_json(host, services::PROVIDERS, "get_state", &Value::Null).await
}

fn connected(state: &ProviderStateRes) -> impl Iterator<Item = &ProviderPreset> {
    state.providers.iter().filter(|p| {
        if p.id == state.active_provider_id {
            state.ready
        } else {
            p.key_source != KeySource::Missing
        }
    })
}

fn available<'a>(
    state: &'a ProviderStateRes,
    p: &'a ProviderPreset,
) -> impl Iterator<Item = &'a str> {
    let active = (p.id == state.active_provider_id).then_some(&state.active_model);
    active
        .into_iter()
        .chain(&p.models)
        .chain(p.fast_models.iter().map(|f| &f.model))
        .map(String::as_str)
        .filter(|model| !model.trim().is_empty())
}

pub(crate) fn choices(state: &ProviderStateRes) -> Vec<Choice> {
    let mut items = Vec::new();
    for p in connected(state) {
        let mut seen = std::collections::HashSet::new();
        for model in available(state, p).filter(|model| seen.insert(*model)) {
            items.push(Choice::new(p, model));
        }
    }
    items
}

pub(crate) fn ranked(state: &ProviderStateRes, prefs: &Settings) -> Vec<Choice> {
    if prefs.mode == Mode::Specific {
        return prefs
            .selection
            .iter()
            .filter(|choice| {
                connected(state).any(|p| {
                    p.id == choice.provider_id && available(state, p).any(|m| m == choice.model)
                })
            })
            .cloned()
            .collect();
    }
    let mut ranked = Vec::new();
    for p in connected(state) {
        let fast = p
            .fast_models
            .iter()
            .filter(|f| !f.model.trim().is_empty())
            .max_by_key(|f| f.priority);
        let Some(model) = fast
            .map(|f| f.model.as_str())
            .or_else(|| available(state, p).next())
        else {
            continue;
        };
        let rank = (
            p.fast_text_ready,
            fast.map(|f| f.priority),
            p.id == state.active_provider_id,
        );
        ranked.push((Reverse(rank), Choice::new(p, model)));
    }
    ranked.sort_by_key(|(rank, _)| *rank);
    ranked
        .into_iter()
        .take(3)
        .map(|(_, choice)| choice)
        .collect()
}
