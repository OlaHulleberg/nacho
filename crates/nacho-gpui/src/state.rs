use std::collections::{BTreeMap, HashMap};

use nacho_contracts::exec::CodeModeRunRes;
use nacho_contracts::session::{SessionEvent, SessionMeta};
use nacho_contracts::ui::{UiSlot, UiSnapshot, UiSurface};
use serde::{Deserialize, Serialize};

use crate::client::EndpointKind;
use crate::theme::NachoThemeMode;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum InspectorTab {
    #[default]
    Plugins,
    Workspace,
    PluginSurface(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelToggle {
    #[default]
    Open,
    Closed,
}

impl PanelToggle {
    pub fn toggle(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::Closed => Self::Open,
        }
    }

    pub fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConnectionStatus {
    #[default]
    Disconnected,
    Connected,
    Error(String),
}

impl ConnectionStatus {
    pub fn label(&self) -> &str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::Connected => "Connected",
            Self::Error(_) => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PluginStateDto {
    Pending { missing: Vec<String> },
    Active,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSnapshotDto {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub requires: Vec<String>,
    pub state: PluginStateDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KernelStatusSnapshot {
    #[serde(default)]
    pub plugins: Vec<PluginSnapshotDto>,
    #[serde(default)]
    pub active_services: Vec<String>,
    #[serde(default)]
    pub active_subscriptions: usize,
    #[serde(default)]
    pub active_interceptors: usize,
    #[serde(default)]
    pub active_scopes: usize,
    #[serde(default)]
    pub active_handles: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginSummary {
    pub id: String,
    pub version: String,
    pub provides: Vec<String>,
    pub requires: Vec<String>,
    pub state: PluginStateDto,
}

impl From<&PluginSnapshotDto> for PluginSummary {
    fn from(snapshot: &PluginSnapshotDto) -> Self {
        Self {
            id: snapshot.id.clone(),
            version: snapshot.version.clone(),
            provides: snapshot.provides.clone(),
            requires: snapshot.requires.clone(),
            state: snapshot.state.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeExecOutcome {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub files_modified: Vec<String>,
    pub files_deleted: Vec<String>,
    pub backend_used: String,
}

impl From<CodeModeRunRes> for CodeExecOutcome {
    fn from(res: CodeModeRunRes) -> Self {
        Self {
            stdout: res.stdout,
            stderr: res.stderr,
            exit_code: res.exit_code,
            files_modified: res.files_modified,
            files_deleted: res.files_deleted,
            backend_used: res.backend_used,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineItem {
    UserPrompt {
        seq: u64,
        content: String,
    },
    AssistantReply {
        seq: u64,
        content: String,
    },
    CodeExec {
        seq: u64,
        call_id: String,
        language: String,
        backend: String,
        code: String,
        outcome: Option<CodeExecOutcome>,
    },
    SystemError {
        seq: u64,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub struct AppViewState {
    pub endpoint: EndpointKind,
    pub connection: ConnectionStatus,
    pub sessions: Vec<SessionMeta>,
    pub selected_session_id: Option<String>,
    pub timeline: Vec<TimelineItem>,
    pub kernel_status: KernelStatusSnapshot,
    pub workspace_files: BTreeMap<String, String>,
    pub selected_workspace_file: Option<String>,
    pub inspector_tab: InspectorTab,
    pub sidebar_toggle: PanelToggle,
    pub inspector_toggle: PanelToggle,
    pub connection_drawer: PanelToggle,
    pub theme_mode: NachoThemeMode,
    pub busy_label: Option<String>,
    pub status_notice: Option<String>,
    pub model_provider: String,
    pub model_name: String,
    pub ui: UiSnapshot,
}

impl Default for AppViewState {
    fn default() -> Self {
        Self {
            endpoint: EndpointKind::default_local(),
            connection: ConnectionStatus::Disconnected,
            sessions: Vec::new(),
            selected_session_id: None,
            timeline: Vec::new(),
            kernel_status: KernelStatusSnapshot::default(),
            workspace_files: BTreeMap::new(),
            selected_workspace_file: None,
            inspector_tab: InspectorTab::Plugins,
            sidebar_toggle: PanelToggle::Open,
            inspector_toggle: PanelToggle::Open,
            connection_drawer: PanelToggle::Closed,
            theme_mode: NachoThemeMode::Dark,
            busy_label: None,
            status_notice: None,
            model_provider: "mock".to_owned(),
            model_name: "mock-v1".to_owned(),
            ui: UiSnapshot::default(),
        }
    }
}

impl AppViewState {
    pub fn plugin_summaries(&self) -> Vec<PluginSummary> {
        self.kernel_status
            .plugins
            .iter()
            .map(PluginSummary::from)
            .collect()
    }

    pub fn selected_file_content(&self) -> Option<(&str, &str)> {
        let path = self.selected_workspace_file.as_deref()?;
        self.workspace_files
            .get_key_value(path)
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn selected_session_meta(&self) -> Option<&SessionMeta> {
        let id = self.selected_session_id.as_deref()?;
        self.sessions.iter().find(|session| session.id == id)
    }

    pub fn reconcile_workspace_selection(&mut self) {
        let valid = self
            .selected_workspace_file
            .as_ref()
            .is_some_and(|path| self.workspace_files.contains_key(path));
        if !valid {
            self.selected_workspace_file = self.workspace_files.keys().next().cloned();
        }
    }

    pub fn reconcile_ui_selection(&mut self) {
        if let InspectorTab::PluginSurface(ref id) = self.inspector_tab {
            let exists = self.ui.surfaces.iter().any(|surface| {
                surface.id == *id && matches!(surface.slot, UiSlot::InspectorTab { .. })
            });
            if !exists {
                self.inspector_tab = InspectorTab::Plugins;
            }
        }
    }

    pub fn surfaces_for_slot(&self, matcher: impl Fn(&UiSlot) -> bool) -> Vec<&UiSurface> {
        let mut out: Vec<&UiSurface> = self
            .ui
            .surfaces
            .iter()
            .filter(|surface| matcher(&surface.slot))
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.priority));
        out
    }

    pub fn main_replacement_surface(&self) -> Option<&UiSurface> {
        let target_id = self.ui.layout.replace_main_surface.as_deref()?;
        self.ui
            .surfaces
            .iter()
            .find(|surface| surface.id == target_id && matches!(surface.slot, UiSlot::MainView))
    }

    pub fn active_plugin_count(&self) -> usize {
        self.kernel_status
            .plugins
            .iter()
            .filter(|p| matches!(p.state, PluginStateDto::Active))
            .count()
    }

    pub fn sidebar_visible(&self) -> bool {
        self.ui.layout.show_sidebar.unwrap_or(true) && self.sidebar_toggle.is_open()
    }

    pub fn sidebar_width(&self) -> f32 {
        f32::from(self.ui.layout.sidebar_width.unwrap_or(244))
    }

    pub fn inspector_visible(&self) -> bool {
        self.ui.layout.show_inspector.unwrap_or(true) && self.inspector_toggle.is_open()
    }

    pub fn inspector_width(&self) -> f32 {
        f32::from(self.ui.layout.inspector_width.unwrap_or(340))
    }

    pub fn status_bar_visible(&self) -> bool {
        let has_status_bar = self
            .ui
            .surfaces
            .iter()
            .any(|surface| matches!(surface.slot, UiSlot::StatusBar));
        has_status_bar && self.ui.layout.show_status_bar.unwrap_or(true)
    }
}

#[derive(Debug, Deserialize)]
struct TextMessagePayload {
    #[serde(default)]
    content: String,
}

#[derive(Debug, Deserialize)]
struct ToolCallPayload {
    #[serde(default)]
    call_id: String,
    #[serde(default)]
    code: String,
    #[serde(default = "default_lang")]
    language: String,
    #[serde(default = "default_backend")]
    backend: String,
}

#[derive(Debug, Deserialize)]
struct ToolResultPayload {
    #[serde(default)]
    call_id: String,
    result: CodeModeRunRes,
}

fn default_lang() -> String {
    "js".to_owned()
}

fn default_backend() -> String {
    "auto".to_owned()
}

pub fn project_timeline(events: &[SessionEvent]) -> Vec<TimelineItem> {
    let mut items = Vec::new();
    let mut call_indices: HashMap<String, usize> = HashMap::new();
    for event in events {
        push_projected_event(event, &mut items, &mut call_indices);
    }
    items
}

fn push_projected_event(
    event: &SessionEvent,
    items: &mut Vec<TimelineItem>,
    call_indices: &mut HashMap<String, usize>,
) {
    match event.kind.as_str() {
        "user_message" => push_text_item(event, false, items),
        "assistant_message" => push_text_item(event, true, items),
        "tool_call" => push_tool_call(event, items, call_indices),
        "tool_result" => apply_tool_result(event, items, call_indices),
        "error" => push_error_item(event, items),
        _ => {}
    }
}

fn push_text_item(event: &SessionEvent, assistant: bool, items: &mut Vec<TimelineItem>) {
    let Ok(payload) = serde_json::from_value::<TextMessagePayload>(event.payload.clone()) else {
        return;
    };
    let item = if assistant {
        TimelineItem::AssistantReply {
            seq: event.seq,
            content: payload.content,
        }
    } else {
        TimelineItem::UserPrompt {
            seq: event.seq,
            content: payload.content,
        }
    };
    items.push(item);
}

fn push_error_item(event: &SessionEvent, items: &mut Vec<TimelineItem>) {
    let message = serde_json::from_value::<TextMessagePayload>(event.payload.clone())
        .map(|p| p.content)
        .unwrap_or_else(|_| event.payload.to_string());
    items.push(TimelineItem::SystemError {
        seq: event.seq,
        message,
    });
}

fn push_tool_call(
    event: &SessionEvent,
    items: &mut Vec<TimelineItem>,
    call_indices: &mut HashMap<String, usize>,
) {
    let Ok(call) = serde_json::from_value::<ToolCallPayload>(event.payload.clone()) else {
        return;
    };
    let idx = items.len();
    if !call.call_id.is_empty() {
        call_indices.insert(call.call_id.clone(), idx);
    }
    items.push(TimelineItem::CodeExec {
        seq: event.seq,
        call_id: call.call_id,
        language: call.language,
        backend: normalize_backend_label(&call.backend),
        code: call.code,
        outcome: None,
    });
}

fn apply_tool_result(
    event: &SessionEvent,
    items: &mut Vec<TimelineItem>,
    call_indices: &HashMap<String, usize>,
) {
    let Ok(res) = serde_json::from_value::<ToolResultPayload>(event.payload.clone()) else {
        return;
    };
    let outcome = CodeExecOutcome::from(res.result);
    if let Some(&idx) = call_indices.get(&res.call_id)
        && let Some(TimelineItem::CodeExec {
            backend,
            outcome: slot,
            ..
        }) = items.get_mut(idx)
    {
        if !outcome.backend_used.is_empty() {
            *backend = normalize_backend_label(&outcome.backend_used);
        }
        *slot = Some(outcome);
        return;
    }
    items.push(TimelineItem::CodeExec {
        seq: event.seq,
        call_id: res.call_id,
        language: "js".to_owned(),
        backend: normalize_backend_label(&outcome.backend_used),
        code: String::new(),
        outcome: Some(outcome),
    });
}

pub fn normalize_backend_label(raw: &str) -> String {
    match raw {
        "local_wasm" | "local-wasm" => "local-wasm".to_owned(),
        "isolate" | "cf_isolate" | "cf-isolate" => "cf-isolate".to_owned(),
        "container" | "cf_container" | "cf-container" => "cf-container".to_owned(),
        "" => "auto".to_owned(),
        other => other.replace('_', "-"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projects_and_correlates_timeline_events() {
        let events = vec![
            SessionEvent {
                seq: 1,
                session_id: "s1".to_owned(),
                kind: "user_message".to_owned(),
                payload: json!({ "role": "user", "content": "Run math" }),
            },
            SessionEvent {
                seq: 2,
                session_id: "s1".to_owned(),
                kind: "tool_call".to_owned(),
                payload: json!({
                    "call_id": "call-1",
                    "code": "1 + 1",
                    "language": "js",
                    "backend": "local_wasm"
                }),
            },
            SessionEvent {
                seq: 3,
                session_id: "s1".to_owned(),
                kind: "tool_result".to_owned(),
                payload: json!({
                    "call_id": "call-1",
                    "result": {
                        "stdout": "2\n",
                        "stderr": "",
                        "exit_code": 0,
                        "files_modified": ["out.txt"],
                        "files_deleted": [],
                        "backend_used": "local_wasm"
                    }
                }),
            },
            SessionEvent {
                seq: 4,
                session_id: "s1".to_owned(),
                kind: "assistant_message".to_owned(),
                payload: json!({ "role": "assistant", "content": "Result is 2." }),
            },
        ];

        let projected = project_timeline(&events);
        assert_eq!(projected.len(), 3);
        assert!(matches!(
            &projected[0],
            TimelineItem::UserPrompt { seq: 1, content } if content == "Run math"
        ));
        assert!(matches!(
            &projected[1],
            TimelineItem::CodeExec {
                seq: 2,
                backend,
                outcome: Some(out),
                ..
            } if backend == "local-wasm" && out.stdout == "2\n" && out.files_modified == ["out.txt"]
        ));
        assert!(matches!(
            &projected[2],
            TimelineItem::AssistantReply { seq: 4, content } if content == "Result is 2."
        ));
    }
}
