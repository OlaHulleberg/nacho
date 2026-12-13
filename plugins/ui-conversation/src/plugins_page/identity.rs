use super::*;
use nacho_contracts::agent::AgentEngineDescriptor;
use nacho_contracts::providers::{ProviderPreset, ProviderStateRes};
use nacho_contracts::runtime::{ListRuntimesRes, RuntimeTarget};

#[derive(Default)]
pub(super) struct PluginContext {
    pub(super) catalog: BTreeMap<String, CatalogItemView>,
    icons: BTreeMap<String, String>,
    providers: BTreeMap<String, ProviderPreset>,
    runtimes: BTreeMap<String, RuntimeTarget>,
    engine: Option<AgentEngineDescriptor>,
}

pub(super) enum ConfigureLink {
    Provider(String),
    Runtime,
}

pub(super) async fn load_context<H: Host>(
    host: &H,
    repos: Option<&mut ReposState>,
    icons: BTreeMap<String, String>,
) -> PluginContext {
    let mut ctx = PluginContext {
        icons,
        ..Default::default()
    };
    if let Ok(value) = host
        .call(services::PROVIDERS, "get_state", Value::Null)
        .await
        && let Ok(state) = serde_json::from_value::<ProviderStateRes>(value)
    {
        ctx.providers = unique_owners(
            state
                .providers
                .into_iter()
                .filter(|preset| preset.service.starts_with("service.provider.")),
            |preset| &preset.plugin_id,
        );
    }
    if let Ok(value) = host.call(services::RUNTIMES, "list", Value::Null).await
        && let Ok(list) = serde_json::from_value::<ListRuntimesRes>(value)
    {
        ctx.runtimes = unique_owners(list.runtimes, |target| &target.plugin_id);
    }
    ctx.engine = host
        .call(services::LOOP, "describe", Value::Null)
        .await
        .ok()
        .and_then(|value| serde_json::from_value(value).ok());
    if let Some(state) = repos {
        for item in &mut state.catalog {
            if !item
                .icon
                .as_deref()
                .is_some_and(|icon| icon.trim().starts_with("<svg"))
                && let Some(icon) = ctx.live_icon(&item.id, &item.provides)
            {
                item.icon = Some(icon.to_owned());
            }
            ctx.catalog.insert(item.id.clone(), item.clone());
        }
    }
    ctx
}

fn unique_owners<T>(
    items: impl IntoIterator<Item = T>,
    owner: impl Fn(&T) -> &String,
) -> BTreeMap<String, T> {
    let mut indexed = BTreeMap::new();
    for item in items {
        let id = owner(&item);
        if !id.is_empty() {
            indexed
                .entry(id.clone())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(item));
        }
    }
    indexed
        .into_iter()
        .filter_map(|(id, item)| Some((id, item?)))
        .collect()
}

impl PluginContext {
    pub(super) fn name(&self, id: &str) -> String {
        self.catalog.get(id).map_or_else(
            || repos_view::title(id.strip_prefix("nacho.").unwrap_or(id)),
            repos_view::name,
        )
    }

    pub(super) fn configuration(&self, id: &str) -> (Option<String>, Option<ConfigureLink>) {
        if let Some(provider) = self.providers.get(id) {
            return (
                Some(provider.label.clone()),
                Some(ConfigureLink::Provider(provider.id.clone())),
            );
        }
        if let Some(runtime) = self.runtimes.get(id) {
            return (Some(runtime.label.clone()), Some(ConfigureLink::Runtime));
        }
        (None, None)
    }

    pub(super) fn icon(&self, row: &PluginRow) -> &str {
        self.catalog
            .get(&row.id)
            .and_then(|item| item.icon.as_deref())
            .filter(|icon| !icon.trim().is_empty())
            .or_else(|| self.live_icon(&row.id, &row.provides))
            .unwrap_or_else(|| fallback_icon(row))
    }

    fn live_icon(&self, id: &str, provides: &[String]) -> Option<&str> {
        let engine = self
            .engine
            .as_ref()
            .filter(|_| provides.iter().any(|s| s == services::LOOP));
        [
            self.icons.get(id).map(String::as_str),
            self.providers.get(id).and_then(|p| p.icon.as_deref()),
            self.runtimes.get(id).map(|r| r.icon.as_str()),
            engine.map(|e| e.icon.as_str()),
        ]
        .into_iter()
        .flatten()
        .find(|icon| !icon.trim().is_empty())
    }
}
