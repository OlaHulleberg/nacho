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

fn listed_models(p: &ProviderPreset) -> impl Iterator<Item = &str> {
    p.models.iter().map(|m| m.trim()).filter(|m| !m.is_empty())
}

fn best_fast_model(p: &ProviderPreset) -> Option<(&str, u16)> {
    let unlisted = listed_models(p).next().is_none();
    p.fast_models
        .iter()
        .map(|f| (f.model.trim(), f.priority))
        .filter(|(model, _)| !model.is_empty())
        .filter(|(model, _)| unlisted || listed_models(p).any(|m| m == *model))
        .max_by_key(|(_, priority)| *priority)
}

fn available<'a>(
    state: &'a ProviderStateRes,
    p: &'a ProviderPreset,
) -> impl Iterator<Item = &'a str> {
    let active = (p.id == state.active_provider_id).then_some(state.active_model.trim());
    let fallback = if listed_models(p).next().is_none() {
        p.fast_models.as_slice()
    } else {
        &[]
    };
    active
        .into_iter()
        .chain(listed_models(p))
        .chain(fallback.iter().map(|f| f.model.trim()))
        .filter(|model| !model.is_empty())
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
        let fast = best_fast_model(p);
        let Some(model) = fast
            .map(|(model, _)| model)
            .or_else(|| available(state, p).next())
        else {
            continue;
        };
        let rank = (
            p.fast_text_ready,
            fast.map(|(_, priority)| priority),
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
