use nacho_contracts::llm::ReasoningEffort;
use nacho_contracts::providers::ProviderPreset;
use nacho_contracts::services;
use nacho_contracts::session::SessionEvent;
use nacho_contracts::ui::{Align, Axis, BorderSide, NodeStyle, TextSize, UiNode, UiTone};
use serde::Deserialize;

use crate::nodes;
use crate::providers::{self, ProvidersView};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(super) struct TurnModelMeta {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub reasoning_effort_value: Option<String>,
}

pub(super) fn extract(event: &SessionEvent) -> Option<TurnModelMeta> {
    let raw = event.payload.get("model")?;
    let meta: TurnModelMeta = serde_json::from_value(raw.clone()).ok()?;
    (!meta.model.trim().is_empty()).then_some(meta)
}

pub(super) fn render_switch(
    prev: &TurnModelMeta,
    next: &TurnModelMeta,
    providers: &ProvidersView,
) -> UiNode {
    let show_reasoning = prev.reasoning_effort != next.reasoning_effort
        || prev.reasoning_effort_value != next.reasoning_effort_value
        || prev.reasoning_effort.is_some()
        || next.reasoning_effort.is_some()
        || prev.reasoning_effort_value.is_some()
        || next.reasoning_effort_value.is_some();
    let (from_icon, from_label) = resolve_display(prev, providers, show_reasoning);
    let (to_icon, to_label) = resolve_display(next, providers, show_reasoning);
    let from = nodes::row(
        5,
        vec![
            nodes::icon(&from_icon, 12, UiTone::Muted),
            nodes::text(&from_label, TextSize::Xs, UiTone::Muted),
        ],
    );
    let to = nodes::row(
        5,
        vec![
            nodes::icon(&to_icon, 12, UiTone::Default),
            nodes::text(&to_label, TextSize::Xs, UiTone::Default),
        ],
    );
    let center = nodes::row(
        7,
        vec![from, nodes::icon("arrow-right", 11, UiTone::Muted), to],
    );
    nodes::boxed(
        NodeStyle {
            axis: Axis::Horizontal,
            align: Some(Align::Center),
            gap: Some(12),
            padding_y: Some(4),
            animation: Some(nodes::fade_in()),
            ..NodeStyle::default()
        },
        vec![hairline(), center, hairline()],
    )
}

fn hairline() -> UiNode {
    nodes::boxed(
        NodeStyle {
            flex_grow: Some(1),
            height: Some(1),
            border: Some(BorderSide::Top),
            ..NodeStyle::default()
        },
        Vec::new(),
    )
}

fn resolve_display(
    meta: &TurnModelMeta,
    providers: &ProvidersView,
    show_reasoning: bool,
) -> (String, String) {
    let preset = find_provider(meta, &providers.state.providers);
    let icon = resolve_icon(preset, providers);
    let base = preset
        .and_then(|p| p.model_labels.get(&meta.model).cloned())
        .unwrap_or_else(|| providers::split_model_display(&meta.model).0.to_owned());
    let label = if show_reasoning {
        format!(
            "{base} · {}",
            providers::reasoning_label_for_model(
                preset,
                &meta.model,
                meta.reasoning_effort,
                meta.reasoning_effort_value.as_deref(),
            )
        )
    } else {
        base
    };
    (icon, label)
}

fn find_provider<'a>(
    meta: &TurnModelMeta,
    providers: &'a [ProviderPreset],
) -> Option<&'a ProviderPreset> {
    providers
        .iter()
        .find(|p| p.protocol == meta.provider && p.models.iter().any(|m| m == &meta.model))
        .or_else(|| {
            providers
                .iter()
                .find(|p| p.protocol == meta.provider || p.id == meta.provider)
        })
}

fn resolve_icon(preset: Option<&ProviderPreset>, providers: &ProvidersView) -> String {
    if let Some(p) = preset {
        if p.service == services::ACP_REMOTE {
            return p
                .icon
                .clone()
                .unwrap_or_else(|| "terminal".to_owned());
        }
        if let Some(engine) = &providers.engine {
            return engine.icon.clone();
        }
        if let Some(icon) = &p.icon {
            return icon.clone();
        }
    }
    providers
        .engine
        .as_ref()
        .map_or_else(|| "sparkles".to_owned(), |e| e.icon.clone())
}
