#![allow(clippy::expect_used)]

use std::sync::Mutex;

use nacho_contracts::ui::{SuggestGroup, Suggestion, UiNode, UiSurface};
use serde_json::{Value, json};

use super::{FakeHost, block_on, projects, provider_state, runtimes};
use crate::api;
use crate::manifest::SERVICE;

fn host_with_commands(commands: Value) -> FakeHost {
    FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        command_list: Mutex::new(commands),
        ..FakeHost::default()
    }
}

fn composer_suggest(host: &FakeHost) -> Vec<SuggestGroup> {
    let value = block_on(api::dispatch(host, SERVICE, "render_ui", Value::Null)).expect("render");
    let surface: UiSurface = serde_json::from_value(value).expect("surface");
    find_suggest(&surface.root).expect("composer")
}

fn find_suggest(node: &UiNode) -> Option<Vec<SuggestGroup>> {
    match node {
        UiNode::Composer { suggest, .. } => Some(suggest.clone()),
        UiNode::Box { children, .. }
        | UiNode::Clickable { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Column { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Card { children, .. } => children.iter().find_map(find_suggest),
        UiNode::SplitPane { first, second, .. } => {
            find_suggest(first).or_else(|| find_suggest(second))
        }
        _ => None,
    }
}

#[test]
fn composer_offers_registered_commands_after_a_slash() {
    let host = host_with_commands(json!({ "commands": [
        { "name": "compact", "description": "Compact the conversation" },
        { "name": "swarm", "description": "" }
    ] }));
    let expected = SuggestGroup {
        trigger: '/',
        items: vec![
            Suggestion {
                label: "compact".to_owned(),
                detail: Some("Compact the conversation".to_owned()),
                insert: "/compact ".to_owned(),
            },
            Suggestion {
                label: "swarm".to_owned(),
                detail: None,
                insert: "/swarm ".to_owned(),
            },
        ],
    };
    assert_eq!(composer_suggest(&host), vec![expected]);
}

#[test]
fn composer_has_no_suggestions_without_commands() {
    assert!(composer_suggest(&host_with_commands(json!({ "commands": [] }))).is_empty());
}

#[test]
fn composer_has_no_suggestions_when_the_registry_is_missing() {
    assert!(composer_suggest(&host_with_commands(Value::Null)).is_empty());
}

#[test]
fn skips_projects_list_files_when_no_project_is_bound() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(json!({ "projects": [], "active_project_id": null })),
        command_list: Mutex::new(json!({ "commands": [] })),
        ..FakeHost::default()
    };
    assert!(composer_suggest(&host).is_empty());
    assert!(
        !host
            .calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|call| call == "service.projects.list_files")
    );
}

#[test]
fn queries_projects_list_files_when_active_project_exists() {
    let host = FakeHost {
        providers: Mutex::new(provider_state(true)),
        runtimes: Mutex::new(runtimes(true)),
        projects: Mutex::new(projects()),
        project_files: Mutex::new(json!({
            "entries": [
                { "path": "src/lib.rs", "size_bytes": 10, "is_dir": false }
            ]
        })),
        command_list: Mutex::new(json!({ "commands": [] })),
        ..FakeHost::default()
    };
    let groups = composer_suggest(&host);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].trigger, '@');
    assert_eq!(groups[0].items[0].label, "src/lib.rs");
    assert!(
        host.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|call| call == "service.projects.list_files")
    );
}
