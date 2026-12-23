use super::{Item, harnesses::Harnesses};
use crate::Thread;
use nacho_contracts::{
    llm::ModelConfig,
    providers::{ProviderPreset, ResolveModelReq, non_default_account_id, normalize_account_id},
};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

#[derive(Deserialize)]
struct Settings {
    base_url: Option<String>,
    api_key: Option<String>,
    custom_model: Option<String>,
    #[serde(default)]
    fetched_models: Vec<String>,
}

struct Provider {
    account: Option<String>,
    protocol: String,
    base_url: String,
    models: Vec<String>,
}

#[expect(
    dead_code,
    reason = "Plugin manifests include constants for non-catalog services"
)]
mod metadata {
    include!(concat!(env!("OUT_DIR"), "/worker_presets.rs"));
}

fn worker_preset(id: &str) -> Option<&'static ProviderPreset> {
    static PRESETS: std::sync::LazyLock<BTreeMap<String, ProviderPreset>> =
        std::sync::LazyLock::new(|| {
            metadata::presets()
                .into_iter()
                .map(|p| (p.id.clone(), p))
                .collect()
        });
    PRESETS.get(id)
}

impl Thread {
    pub fn model_index(&self, models: &[ModelConfig]) -> Option<usize> {
        let selection = self.model.as_ref()?;
        let id = selection.provider_id.as_deref()?;
        let name = selection.model.as_deref()?.trim();
        let account = normalize_account_id(selection.account_id.as_deref());
        let (protocol, url) = if let Some(harness) = id.strip_prefix("acp_") {
            (format!("acp:{harness}"), "")
        } else {
            let preset = worker_preset(id)?;
            (preset.protocol.clone(), preset.default_base_url.as_str())
        };
        let mut matching = models.iter().enumerate().filter(|(_, config)| {
            config.model == name
                && config.provider == protocol
                && config.base_url.as_deref() == Some(url)
                && config.effective_account_id() == account
        });
        let (index, _) = matching.next()?;
        matching.next().is_none().then_some(index)
    }
}

fn provider_key(key: &str) -> Option<(&str, Option<String>)> {
    if let Some(id) = key.strip_prefix("cfg:") {
        return Some((id, None));
    }
    let (id, account) = key.strip_prefix("acct:")?.split_once(':')?;
    Some((id, Some(non_default_account_id(Some(account))?)))
}

impl Provider {
    fn from_sync(key: &str, raw: &str) -> Option<(String, Self)> {
        let (id, account) = provider_key(key)?;
        let preset = worker_preset(id)?;
        let settings: Settings = serde_json::from_str(raw).ok()?;
        if preset.requires_key && settings.api_key.as_deref()?.trim().is_empty() {
            return None;
        }
        let base_url = settings
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .unwrap_or(&preset.default_base_url);
        let available = if settings.fetched_models.is_empty() {
            preset.models.clone()
        } else {
            settings.fetched_models
        };
        let models = settings.custom_model.into_iter().chain(available).collect();
        Some((
            id.into(),
            Self {
                account,
                protocol: preset.protocol.clone(),
                base_url: base_url.into(),
                models,
            },
        ))
    }
}

#[derive(Default)]
pub(super) struct Catalog {
    providers: BTreeMap<String, Vec<Provider>>,
    active: ResolveModelReq,
    pinned: Vec<String>,
}

impl Catalog {
    pub(super) fn load(items: Vec<Item>) -> Self {
        let mut catalog = Self::default();
        for item in items {
            let Some(raw) = item.value_json else { continue };
            match (item.collection.as_str(), item.item_key.as_str()) {
                ("providers", "active") => {
                    catalog.active = serde_json::from_str(&raw).unwrap_or_default()
                }
                ("providers", key) => {
                    if let Some((id, provider)) = Provider::from_sync(key, &raw) {
                        catalog.providers.entry(id).or_default().push(provider);
                    }
                }
                ("ui_prefs", "pinned_models") => {
                    catalog.pinned = serde_json::from_str(&raw).unwrap_or_default();
                }
                _ => {}
            }
        }
        catalog
    }

    fn provider(&self, id: &str, requested: Option<&str>) -> Option<&Provider> {
        let providers = self.providers.get(id)?;
        let selected = requested.or_else(|| {
            self.active
                .account_id
                .as_deref()
                .filter(|_| self.active.provider_id.as_deref() == Some(id))
        });
        let account = non_default_account_id(selected);
        if selected.is_none() && providers.len() == 1 {
            return providers.first();
        }
        providers
            .iter()
            .find(|provider| provider.account == account)
    }

    fn resolve(&self, selection: ResolveModelReq, harnesses: &Harnesses) -> Option<ModelConfig> {
        let id = selection.provider_id?;
        let model = selection.model?.trim().to_owned();
        if model.is_empty() {
            return None;
        }
        let (provider, base_url, account_id) = if let Some(harness) = id.strip_prefix("acp_") {
            if !harnesses.get(&id)?.contains(&model) {
                return None;
            }
            (format!("acp:{harness}"), String::new(), None)
        } else {
            let config = self.provider(&id, selection.account_id.as_deref())?;
            (
                config.protocol.clone(),
                config.base_url.clone(),
                config.account.clone(),
            )
        };
        Some(ModelConfig {
            provider,
            model,
            api_key: None,
            base_url: Some(base_url),
            account_id,
            max_tokens: None,
            reasoning_effort: selection.reasoning_effort,
            reasoning_effort_value: selection.reasoning_effort_value,
            permission_mode: selection.permission_mode.or(self.active.permission_mode),
        })
    }

    pub(super) fn models(
        &self,
        recent: impl Iterator<Item = ResolveModelReq>,
        harnesses: &Harnesses,
    ) -> Vec<ModelConfig> {
        let pins = self.pinned.iter().filter_map(|pin| {
            let (id, model) = pin.split_once("::")?;
            Some(choice(id, model, None))
        });
        let direct = self.providers.iter().flat_map(|(id, providers)| {
            providers.iter().flat_map(move |provider| {
                let account = provider.account.as_deref().unwrap_or("default");
                provider
                    .models
                    .iter()
                    .map(move |model| choice(id, model, Some(account)))
            })
        });
        let available = harnesses
            .iter()
            .flat_map(|(id, models)| models.iter().map(move |model| choice(id, model, None)));
        let mut seen = HashSet::new();
        std::iter::once(self.active.clone())
            .chain(pins)
            .chain(recent)
            .chain(direct)
            .chain(available)
            .filter_map(|req| self.resolve(req, harnesses))
            .filter(|cfg| {
                seen.insert((
                    cfg.provider.clone(),
                    cfg.base_url.clone(),
                    cfg.model.clone(),
                    cfg.account_id.clone(),
                ))
            })
            .collect()
    }
}

fn choice(id: &str, model: &str, account: Option<&str>) -> ResolveModelReq {
    ResolveModelReq {
        provider_id: Some(id.into()),
        model: Some(model.into()),
        account_id: account.map(str::to_owned),
        ..Default::default()
    }
}
