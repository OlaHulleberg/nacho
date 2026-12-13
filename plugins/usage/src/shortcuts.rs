use nacho_contracts::services;
use nacho_contracts::ui::{KeybindingScope, RegisterKeybindingsReq, UiKeybinding};
use serde_json::{Value, json};

use crate::host::{Host, HostError, call_json, call_void};
use crate::manifest::{ID, UI_SHELL_SERVICE, VIEW_ID};
use crate::store::{self, Breakdown, UsagePeriod, UsageTab};

const SHORTCUTS: [(&str, &str, &str); 3] = [
    ("set_tab", "Ctrl+Alt+U", "Next tab"),
    ("set_period", "Ctrl+Alt+P", "Next period"),
    ("set_breakdown", "Ctrl+Alt+G", "Next grouping"),
];

pub(crate) fn tooltip(action: &str, label: &str, active: bool) -> Option<String> {
    let (_, chord, next) = SHORTCUTS.iter().find(|(id, _, _)| *id == action)?;
    let selected = if active { " (selected)" } else { "" };
    Some(format!("{label}{selected} · {next}  {chord}"))
}

pub(crate) async fn register<H: Host>(host: &H) {
    let bindings = SHORTCUTS
        .into_iter()
        .map(|(group, chord, _)| UiKeybinding {
            id: format!("{ID}.{group}"),
            plugin_id: ID.to_owned(),
            chord: chord.to_owned(),
            scope: KeybindingScope::OutsideInputs,
            service: services::USAGE.to_owned(),
            action_id: "cycle".to_owned(),
            payload: json!({ "group": group }),
            priority: 0,
        })
        .collect();
    let request = RegisterKeybindingsReq {
        plugin_id: ID.to_owned(),
        bindings,
    };
    let _ = call_void(host, services::UI, "register_keybindings", &request).await;
}

pub(crate) async fn cycle<H: Host>(host: &H, payload: &Value) -> Result<bool, HostError> {
    let studio: Value = call_json(host, UI_SHELL_SERVICE, "get_state", &Value::Null).await?;
    if studio["active_view"] != VIEW_ID {
        return Ok(false);
    }
    let mut state = store::load_state(host).await;
    match payload["group"].as_str() {
        Some("set_tab") => {
            state.tab = match state.tab {
                UsageTab::Cost => UsageTab::Tokens,
                UsageTab::Tokens => UsageTab::Limits,
                UsageTab::Limits => UsageTab::Cost,
            }
        }
        Some("set_period") if state.tab != UsageTab::Limits => {
            state.period = match state.period {
                UsagePeriod::H24 => UsagePeriod::D7,
                UsagePeriod::D7 => UsagePeriod::D30,
                UsagePeriod::D30 => UsagePeriod::D90,
                UsagePeriod::D90 => UsagePeriod::H24,
            };
        }
        Some("set_breakdown") if state.tab != UsageTab::Limits => {
            state.breakdown = match state.breakdown {
                Breakdown::Model => Breakdown::Provider,
                Breakdown::Provider => Breakdown::Time,
                Breakdown::Time => Breakdown::Model,
            };
        }
        _ => return Ok(false),
    }
    store::save_state(host, &state).await?;
    Ok(true)
}
