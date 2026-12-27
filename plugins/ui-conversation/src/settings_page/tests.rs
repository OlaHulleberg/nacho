use super::*;
use crate::host::HostFuture;
use nacho_contracts::ui::{UiFormFactor, UiViewport};
use std::future::Future;
use std::task::{Context, Poll, Waker};

mod devices;
mod runtimes;

struct SettingsHost;

impl Host for SettingsHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async move {
            match (service, method) {
                ("service.ui.shell", "list_extensions") => Ok(json!({
                    "settings_sections": [
                        {"id":"identity", "label":"Identity", "icon":"key", "order":25,
                         "slot":"settings:identity", "replaces":["accounts"]},
                        {"id":"extra", "label":"Extra", "icon":"star", "slot":"settings:extra"}
                    ]
                })),
                ("service.ui.shell", "render_slot") => {
                    assert_eq!(input["slot"], "settings:identity");
                    assert_eq!(input["client_context"]["viewport"], "medium");
                    let action = Action::new("edit-identity", "service.identity", "edit").build();
                    Ok(json!({"nodes": [action]}))
                }
                _ => Err(HostError::new("missing", method)),
            }
        })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }
}

fn ready<F: Future>(task: F) -> F::Output {
    let mut task = std::pin::pin!(task);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(value) = task.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn render(tab: &str, viewport: UiViewport, form_factor: UiFormFactor) -> Vec<Value> {
    let studio = StudioState {
        active_view: "settings".into(),
        settings_tab: tab.into(),
        ..Default::default()
    };
    let client = UiClientContext {
        viewport,
        form_factor,
        ..Default::default()
    };
    let mut result = Vec::new();
    flatten(
        json!(ready(page(&SettingsHost, &studio, Some(&client)))),
        &mut result,
    );
    result
}

fn flatten(mut node: Value, output: &mut Vec<Value>) {
    let children = node["children"].take();
    output.push(node);
    if let Value::Array(children) = children {
        for child in children {
            flatten(child, output);
        }
    }
}

fn by_id<'a>(nodes: &'a [Value], id: &str) -> &'a Value {
    nodes
        .iter()
        .find(|node| node["id"] == id)
        .unwrap_or(&Value::Null)
}

#[test]
fn narrow_index_lists_ordered_sections_without_rendering_a_detail() {
    assert_eq!(ready(resolve_tab(&SettingsHost, INDEX)), INDEX);
    for viewport in [UiViewport::Compact, UiViewport::Medium] {
        let nodes = render(INDEX, viewport, UiFormFactor::Desktop);
        let back = by_id(&nodes, "settings-back");
        assert_eq!(back["service"], "service.ui.shell");
        assert_eq!(back["action_id"], "back");
        assert_eq!(back["icon"], "arrow-left");
        let tabs: Vec<_> = nodes
            .iter()
            .filter(|node| node["type"] == "clickable")
            .map(|node| {
                assert_eq!(node["service"], "service.ui.shell");
                assert_eq!(node["action_id"], "set_view");
                assert_eq!(node["payload"]["view"], "settings");
                &node["payload"]["tab"]
            })
            .collect();
        assert_eq!(
            tabs,
            [
                "runtimes",
                "identity",
                "devices",
                "workspaces",
                "attachments",
                "appearance",
                "permissions",
                "extra"
            ]
        );
        assert_eq!(
            nodes
                .iter()
                .filter(|node| node["name"] == "chevron-right")
                .count(),
            tabs.len()
        );
        assert!(!nodes.iter().any(|node| node["type"] == "list_item"));
        assert!(
            nodes
                .iter()
                .any(|node| node["value"] == "Night theme · Artwork on")
        );
    }
}

#[test]
fn narrow_appearance_keeps_controls_and_returns_to_index() {
    for form_factor in [UiFormFactor::Desktop, UiFormFactor::Mobile] {
        let nodes = render("appearance", UiViewport::Compact, form_factor);
        let back = by_id(&nodes, "settings-back");
        assert_eq!(back["service"], "service.ui.shell");
        assert_eq!(back["action_id"], "set_view");
        assert_eq!(back["payload"], json!({"view":"settings", "tab":"__index"}));
        assert_eq!(
            nodes
                .iter()
                .filter(|node| node["value"] == "Appearance")
                .count(),
            1
        );
        assert!(by_id(&nodes, "settings-tab-appearance").is_null());
        assert_eq!(by_id(&nodes, "theme-dark")["action_id"], "set_mode");
        assert_eq!(
            by_id(&nodes, "settings-artwork")["action_id"],
            "set_artwork"
        );
        assert_eq!(
            by_id(&nodes, "settings-system-titlebar").is_null(),
            form_factor == UiFormFactor::Mobile
        );
    }
}

#[test]
fn replacement_and_direct_links_render_the_same_slot_with_client_context() {
    for tab in ["accounts", "identity"] {
        let nodes = render(tab, UiViewport::Medium, UiFormFactor::Desktop);
        assert_eq!(
            by_id(&nodes, "edit-identity")["service"],
            "service.identity"
        );
        assert!(by_id(&nodes, "settings-tab-identity").is_null());
    }
}

#[test]
fn wide_and_unknown_keep_the_split_page_and_default_section() {
    for viewport in [UiViewport::Wide, UiViewport::Unknown] {
        let nodes = render(INDEX, viewport, UiFormFactor::Mobile);
        assert_eq!(by_id(&nodes, "settings-tab-runtimes")["active"], true);
        assert_eq!(by_id(&nodes, "settings-tab-identity")["type"], "list_item");
        assert_eq!(by_id(&nodes, "settings-back")["icon"], "x");
        assert_eq!(
            by_id(&nodes, "settings-scroll-runtimes")["style"]["padding_x"],
            24
        );
    }
}

#[test]
fn mobile_shows_available_workspaces_without_asking_for_local_paths() {
    let index = render(INDEX, UiViewport::Compact, UiFormFactor::Mobile);
    assert!(
        index
            .iter()
            .any(|node| node["value"] == "Add a folder or GitHub repository")
    );
    for viewport in [UiViewport::Compact, UiViewport::Wide] {
        let mobile = render("workspaces", viewport, UiFormFactor::Mobile);
        assert!(by_id(&mobile, "project-add").is_null());
        assert!(mobile.iter().any(|node| {
            node["value"]
                .as_str()
                .is_some_and(|text| text.contains("Add a GitHub repository here"))
        }));
        let desktop = render("workspaces", viewport, UiFormFactor::Desktop);
        for nodes in [&mobile, &desktop] {
            assert_eq!(
                by_id(nodes, "project-add-repo")["action_id"],
                "submit_workspace_repo"
            );
            assert!(
                nodes
                    .iter()
                    .any(|node| node["placeholder"] == "owner/repo or GitHub URL"
                        && node["submit_action"] == "submit_workspace_repo")
            );
        }
        assert_eq!(
            by_id(&desktop, "project-add")["action_id"],
            "submit_workspace_folder"
        );
    }
}
