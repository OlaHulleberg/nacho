use nacho_contracts::providers::{KeySource, ProviderStateRes};
use nacho_contracts::runtime::ListRuntimesRes;
use nacho_contracts::services;
use nacho_contracts::session::ListSessionsRes;
use nacho_contracts::ui::{UiNode, UiSnapshot};
use nacho_kernel::{Kernel, Payload};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObserveView {
    Summary,
    Full,
    ModelPicker,
    Sidebar,
    Onboarding,
    Composer,
}

impl ObserveView {
    pub fn parse(raw: &str) -> Self {
        match raw {
            "full" => Self::Full,
            "model_picker" | "models" => Self::ModelPicker,
            "sidebar" | "threads" => Self::Sidebar,
            "onboarding" => Self::Onboarding,
            "composer" => Self::Composer,
            _ => Self::Summary,
        }
    }
}

pub async fn get_snapshot(kernel: &Kernel) -> Result<UiSnapshot, String> {
    let req = Payload::json(&json!({ "include_surfaces": false }))
        .map_err(|e| format!("encode snapshot req: {e}"))?;
    let out = kernel
        .call_service(services::UI, "get_snapshot", req)
        .await
        .map_err(|e| format!("ui.get_snapshot failed: {e}"))?;
    out.parse_json()
        .map_err(|e| format!("decode UiSnapshot: {e}"))
}

pub async fn get_providers(kernel: &Kernel) -> Result<ProviderStateRes, String> {
    let out = kernel
        .call_service(services::PROVIDERS, "get_state", Payload::empty())
        .await
        .map_err(|e| format!("providers.get_state failed: {e}"))?;
    out.parse_json()
        .map_err(|e| format!("decode ProviderStateRes: {e}"))
}

pub async fn get_runtimes(kernel: &Kernel) -> Result<ListRuntimesRes, String> {
    let out = kernel
        .call_service(services::RUNTIMES, "list", Payload::empty())
        .await
        .map_err(|e| format!("runtimes.list failed: {e}"))?;
    out.parse_json()
        .map_err(|e| format!("decode ListRuntimesRes: {e}"))
}

pub async fn get_sessions(kernel: &Kernel) -> Result<ListSessionsRes, String> {
    let out = kernel
        .call_service(services::SESSION, "list_sessions", Payload::empty())
        .await
        .map_err(|e| format!("session.list_sessions failed: {e}"))?;
    out.parse_json()
        .map_err(|e| format!("decode ListSessionsRes: {e}"))
}

pub async fn observe(kernel: &Kernel, view: ObserveView) -> Result<Value, String> {
    let snap = get_snapshot(kernel).await?;
    if view == ObserveView::Full {
        return serde_json::to_value(&snap).map_err(|e| format!("encode snapshot: {e}"));
    }
    let providers = get_providers(kernel).await?;
    let runtimes = get_runtimes(kernel).await?;
    let sessions = get_sessions(kernel).await?;
    let actions = collect_actions(snap.root.as_ref());
    match view {
        ObserveView::ModelPicker => Ok(model_picker_json(&snap, &providers)),
        ObserveView::Sidebar => Ok(sidebar_json(&sessions, &runtimes)),
        ObserveView::Onboarding => Ok(onboarding_json(&snap, &actions)),
        ObserveView::Composer => Ok(composer_json(&snap, &providers)),
        ObserveView::Summary | ObserveView::Full => Ok(json!({
            "version": snap.version,
            "default_runtime": runtimes.default_runtime_id,
            "runtimes": runtimes.runtimes.iter().map(|t| json!({
                "id": t.id, "readiness": t.readiness, "detail": t.status_detail
            })).collect::<Vec<_>>(),
            "ready_providers": ready_provider_ids(&providers),
            "active_provider": providers.active_provider_id,
            "active_model": providers.active_model,
            "thread_count": sessions.sessions.len(),
            "onboarding_active": is_onboarding_active(&actions),
            "visible_actions": actions,
        })),
    }
}

pub fn ready_provider_ids(providers: &ProviderStateRes) -> Vec<String> {
    providers
        .providers
        .iter()
        .filter(|p| p.key_source != KeySource::Missing && !p.models.is_empty())
        .map(|p| p.id.clone())
        .collect()
}

fn is_onboarding_active(actions: &[Value]) -> bool {
    actions
        .iter()
        .any(|a| a["service"].as_str() == Some("service.ui.onboarding"))
}

fn model_picker_json(snap: &UiSnapshot, providers: &ProviderStateRes) -> Value {
    let dropdown = snap
        .root
        .as_ref()
        .and_then(|root| find_dropdown(root, "composer-model-dd"));
    let dropdown_options = dropdown.map(extract_dropdown_options).unwrap_or_default();
    let on_open_action = dropdown.and_then(|node| match node {
        UiNode::Dropdown { on_open_action, .. } => {
            on_open_action.as_ref().and_then(|a| serde_json::to_value(a).ok())
        }
        _ => None,
    });
    json!({
        "active_provider": providers.active_provider_id,
        "active_model": providers.active_model,
        "ready_providers": ready_provider_ids(providers),
        "providers": providers.providers.iter().map(|p| json!({
            "id": p.id,
            "label": p.label,
            "key_source": p.key_source,
            "models": p.models,
        })).collect::<Vec<_>>(),
        "dropdown_options": dropdown_options,
        "on_open_action": on_open_action,
    })
}

fn sidebar_json(sessions: &ListSessionsRes, runtimes: &ListRuntimesRes) -> Value {
    json!({
        "default_runtime": runtimes.default_runtime_id,
        "threads": sessions.sessions.iter().map(|s| json!({
            "id": s.id,
            "title": s.title,
            "archived": s.archived,
            "kind": s.kind,
        })).collect::<Vec<_>>(),
    })
}

fn onboarding_json(snap: &UiSnapshot, actions: &[Value]) -> Value {
    let onboarding_actions: Vec<Value> = actions
        .iter()
        .filter(|a| a["service"].as_str() == Some("service.ui.onboarding"))
        .cloned()
        .collect();
    let texts = snap
        .root
        .as_ref()
        .map(collect_texts)
        .unwrap_or_default();
    json!({
        "active": !onboarding_actions.is_empty(),
        "actions": onboarding_actions,
        "texts": texts.into_iter().take(24).collect::<Vec<_>>(),
    })
}

fn composer_json(snap: &UiSnapshot, providers: &ProviderStateRes) -> Value {
    let mut has_composer = false;
    let mut actions = Vec::new();
    if let Some(root) = snap.root.as_ref() {
        walk_nodes(root, &mut |node| {
            if let UiNode::Composer {
                action_id,
                service,
                placeholder,
                ..
            } = node
            {
                has_composer = true;
                actions.push(json!({
                    "service": service,
                    "action_id": action_id,
                    "placeholder": placeholder,
                }));
            }
        });
    }
    json!({
        "present": has_composer,
        "active_provider": providers.active_provider_id,
        "active_model": providers.active_model,
        "composers": actions,
    })
}

fn collect_actions(root: Option<&UiNode>) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(node) = root {
        walk_nodes(node, &mut |n| match n {
            UiNode::ActionButton {
                label,
                action_id,
                service,
                disabled,
                ..
            } => out.push(json!({
                "kind": "button",
                "label": label,
                "service": service,
                "action_id": action_id,
                "disabled": disabled,
            })),
            UiNode::Clickable {
                action_id, service, ..
            } => out.push(json!({
                "kind": "clickable",
                "service": service,
                "action_id": action_id,
            })),
            UiNode::Composer {
                action_id, service, ..
            } => out.push(json!({
                "kind": "composer",
                "service": service,
                "action_id": action_id,
            })),
            _ => {}
        });
    }
    out
}

fn collect_texts(root: &UiNode) -> Vec<String> {
    let mut out = Vec::new();
    walk_nodes(root, &mut |node| match node {
        UiNode::Text { value, .. } | UiNode::RichText { value, .. } if !value.trim().is_empty() => {
            out.push(value.clone());
        }
        _ => {}
    });
    out
}

fn find_dropdown<'a>(node: &'a UiNode, target_id: &str) -> Option<&'a UiNode> {
    match node {
        UiNode::Dropdown { id, .. } if id == target_id => Some(node),
        UiNode::SplitPane { first, second, .. } => {
            find_dropdown(first, target_id).or_else(|| find_dropdown(second, target_id))
        }
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            children.iter().find_map(|c| find_dropdown(c, target_id))
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => bottom_left
            .iter()
            .chain(bottom_right.iter())
            .find_map(|c| find_dropdown(c, target_id)),
        _ => None,
    }
}

fn extract_dropdown_options(node: &UiNode) -> Vec<Value> {
    let UiNode::Dropdown { items, .. } = node else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| serde_json::to_value(item).ok())
        .collect()
}

fn walk_nodes(node: &UiNode, visit: &mut impl FnMut(&UiNode)) {
    visit(node);
    match node {
        UiNode::SplitPane { first, second, .. } => {
            walk_nodes(first, visit);
            walk_nodes(second, visit);
        }
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Grid { children, .. }
        | UiNode::Card { children, .. }
        | UiNode::Collapsible { children, .. } => {
            for child in children {
                walk_nodes(child, visit);
            }
        }
        UiNode::Composer {
            bottom_left,
            bottom_right,
            ..
        } => {
            for child in bottom_left.iter().chain(bottom_right.iter()) {
                walk_nodes(child, visit);
            }
        }
        _ => {}
    }
}
