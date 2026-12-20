use nacho_contracts::services;
use serde_json::{Value, json};

use super::{FakeHost, action, block_on, host, render};
use crate::state;

fn fixture() -> FakeHost {
    let mut host = host();
    host.respond(
        services::PROJECTS,
        "git_status",
        json!({
            "is_repo": true,
            "files": [
                {"path":"src/main.rs","status":"M","additions":2,"deletions":1},
                {"path":"notes.md","status":"??","additions":0,"deletions":0}
            ],
            "total_additions":2, "total_deletions":1
        }),
    );
    host.respond(
        services::PROJECTS,
        "list_files",
        json!({"entries":[
            {"path":"src/main.rs","size_bytes":120,"is_dir":false},
            {"path":"notes.md","size_bytes":9,"is_dir":false},
            {"path":"clean.rs","size_bytes":24,"is_dir":false}
        ]}),
    );
    host.contents
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert("notes.md".into(), "New notes".into());
    host
}

fn tree(host: &FakeHost) -> Value {
    let surface: Value = serde_json::from_str(&render(host)).unwrap_or_default();
    surface["root"].clone()
}

#[test]
fn long_workspace_labels_stay_with_their_icons_and_expand_in_place() {
    let host = host();
    let name = "workspace-with-a-long-descriptive-project-name";
    let branch = "fix/compact-the-workbench-without-losing-the-full-branch-name";
    host.projects.lock().unwrap()["projects"][0]["name"] = json!(name);
    host.status.lock().unwrap()["branch"] = json!(branch);
    for collapsed in [true, false] {
        let frame = tree(&host);
        let scroll = &frame["children"][0]["children"][1];
        let toggle = &scroll["children"][0];
        assert_eq!(toggle["id"], "changes-collapse-toggle");
        let title = &toggle["children"][0]["children"][0];
        let totals = &toggle["children"][0]["children"][1];
        let detail = &toggle["children"][1];
        assert_eq!(totals["type"], "box");
        assert_eq!(totals["style"]["axis"], "horizontal");
        for (row, icon, text) in [(title, "folder", name), (detail, "git-branch", branch)] {
            assert_eq!(row["type"], "box");
            assert_eq!(row["style"]["axis"], "horizontal");
            assert_eq!(row["children"][0]["name"], icon);
            assert_eq!(row["children"][1]["value"], text);
            assert_eq!(row["children"][1]["truncate"] == true, collapsed);
        }
        assert!(action(&host, "toggle_changes", Value::Null).ok);
    }
}

#[test]
fn file_and_patch_share_totals_without_counting_preview_lines() {
    let host = fixture();
    host.seed_studio(json!({"drawer":"changes","selected_file":"src/main.rs"}));
    let changes = render(&host);
    assert!(changes.contains("Unified diff"));
    assert!(changes.contains("+2 -1"));
    assert!(changes.contains("\"additions\":2"));
    assert!(changes.contains("\"deletions\":1"));
    assert!(!changes.contains("File preview"));
    assert!(action(&host, "set_drawer", json!({"drawer":"files"})).ok);
    let files = render(&host);
    assert!(files.contains("File preview · src/main.rs"));
    assert!(files.contains("\"type\":\"code\""));
    assert!(!files.contains("diff_view"));
    assert!(files.contains("+2 -1"));
    assert!(files.contains("24 B"));
}

#[test]
fn untracked_and_clean_selections_never_request_synthetic_patches() {
    let host = fixture();
    for drawer in ["changes", "files"] {
        host.seed_studio(json!({"drawer":drawer,"selected_file":"notes.md"}));
        let text = render(&host);
        assert!(text.contains("Untracked"));
        assert!(text.contains("New notes"));
        assert!(!text.contains("??"));
        assert!(!text.contains("+0 -0"));
        assert!(!text.contains("diff_view"));
    }
    assert!(action(&host, "select_file", json!({"path":"clean.rs"})).ok);
    assert!(!render(&host).contains("diff_view"));
    assert!(
        !host
            .calls
            .lock()
            .expect("calls")
            .iter()
            .any(|c| c.ends_with("git_diff"))
    );
}

#[test]
fn zero_stats_never_become_fake_totals_or_a_patch() {
    let mut host = host();
    host.respond(
        services::PROJECTS,
        "git_status",
        json!({
            "is_repo": true,
            "files":[{"path":"src/main.rs","status":"M","additions":0,"deletions":0}]
        }),
    );
    host.seed_studio(json!({"drawer":"changes","selected_file":"src/main.rs"}));
    let changes = render(&host);
    assert!(changes.contains("No line changes reported"));
    assert!(!changes.contains("+0"));
    assert!(!changes.contains("-0"));
    assert!(!changes.contains("diff_view"));
}

#[test]
fn local_preview_uses_local_counts_even_when_remote_has_the_same_path() {
    let mut host = fixture();
    host.respond(
        services::RUNTIMES,
        "compute_status",
        json!({
            "session_id":"sess-3", "runtime_id":"remote", "state":"awake",
            "can_sleep":false,"can_pull_changes":true
        }),
    );
    host.respond(services::RUNTIMES, "remote_git_status", super::status());
    host.seed_studio(
        json!({"selected_session_id":"sess-3","drawer":"changes","selected_file":"src/main.rs"}),
    );
    assert!(render(&host).contains("+12 -3"));
    assert!(action(&host, "set_drawer", json!({"drawer":"files"})).ok);
    assert!(render(&host).contains("+2 -1"));
}

#[test]
fn tabs_have_distinct_scroll_ids_and_one_frame_transition() {
    let host = host();
    for drawer in ["changes", "files", "agents"] {
        host.seed_studio(json!({"drawer":drawer,"selected_session_id":"sess-3"}));
        let frame = tree(&host);
        assert_eq!(frame["style"]["key"], "workbench-frame");
        assert_eq!(frame["style"]["layout_transition"]["duration_ms"], 210);
        let card = &frame["children"][0];
        assert_eq!(card["style"]["animation"]["duration_ms"], 210);
        assert_eq!(card["children"][1]["id"], format!("drawer-scroll-{drawer}"));
    }
}

#[test]
fn empty_agents_offer_one_draft_action_and_hide_empty_groups() {
    let host = host();
    host.seed_studio(json!({"drawer":"agents","selected_session_id":"sess-3"}));
    let agents = render(&host);
    assert!(agents.contains("Track subagents"));
    assert!(agents.contains("client.input"));
    assert!(agents.contains("Add example to draft"));
    assert!(!agents.contains("Swarm Board"));
    assert!(!agents.contains("Subagents"));
    host.seed_studio(json!({"drawer":"agents","selected_session_id":"sess-1"}));
    let active = render(&host);
    assert!(active.contains("Running worker"));
    assert!(!active.contains("Add example to draft"));
    assert!(!active.contains("Swarm Board"));
}

#[test]
fn removed_tab_highlights_changes_and_drops_its_slot() {
    let host = host();
    host.seed_studio(json!({"drawer":"gone"}));
    let frame = tree(&host);
    let card = &frame["children"][0];
    let first = &card["children"][0]["children"][0]["children"][0]["children"][0];
    assert_eq!(first["id"], "drawer-tab-changes");
    assert_eq!(first["active"], true);
    assert_eq!(card["children"][1]["id"], "drawer-scroll-changes");
    assert!(
        !host
            .calls
            .lock()
            .expect("calls")
            .iter()
            .any(|c| c.ends_with("render_slot"))
    );
    assert!(!action(&host, "set_drawer", json!({"drawer":"gone"})).ok);
}

#[test]
fn stale_actions_cannot_reopen_the_drawer_or_cross_threads() {
    let host = host();
    host.seed_studio(json!({"drawer":"files","selected_session_id":"sess-1"}));
    let stale = block_on(state::load(&host)).expect("studio");
    let closed = json!({"drawer":"closed","selected_session_id":"sess-1"});
    host.seed_studio(closed.clone());
    assert!(
        !block_on(state::save(
            &host,
            stale,
            json!({"selected_file":"notes.md"})
        ))
        .expect("compare")
    );
    let payload = json!({"drawer":"agents","session_id":"sess-1"});
    assert!(!action(&host, "set_drawer", payload.clone()).ok);
    assert!(!render(&host).contains("workbench-frame"));
    assert_eq!(host.studio(), closed);
    for session in [Value::Null, json!("sess-2")] {
        host.seed_studio(json!({"drawer":"changes","selected_session_id":session}));
        assert!(!action(&host, "set_drawer", payload.clone()).ok);
        assert_eq!(host.studio()["drawer"], "changes");
    }
}

#[test]
fn missing_workspace_still_offers_navigation() {
    let host = FakeHost::default();
    for drawer in ["changes", "files"] {
        host.seed_studio(json!({"drawer":drawer,"selected_session_id":"sess-3"}));
        let text = render(&host);
        assert!(text.contains("Choose a workspace"));
        assert!(text.contains("close_drawer"));
        assert!(!text.contains("Working tree clean"));
    }
}

#[test]
fn deselected_workspace_does_not_fall_back_to_first_project() {
    let mut host = host();
    host.respond(
        services::PROJECTS,
        "list",
        json!({"projects":[super::project()],"active_project_id":null}),
    );
    host.seed_studio(json!({"drawer":"files"}));
    assert!(render(&host).contains("No workspace selected"));
}

#[test]
fn changing_tabs_only_updates_the_owned_fields() {
    let host = host();
    let mut studio = json!({"selected_session_id":"sess-3","drawer":"changes","drafts":{"custom":true},"active_view":"chat"});
    host.seed_studio(studio.clone());
    let payload = json!({"drawer":"files","session_id":"sess-3"});
    assert!(action(&host, "set_drawer", payload).ok);
    studio["drawer"] = json!("files");
    assert_eq!(host.studio(), studio);
}
