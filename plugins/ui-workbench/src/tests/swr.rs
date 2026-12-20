use nacho_contracts::ui::UiSlotUpdatedEvent;
use nacho_contracts::{services, topics};
use serde_json::{Value, json};

use super::{FakeHost, action, api, block_on, host, render, status};
use crate::cache::{self, COMPUTE_STATUS_TTL_MS, GIT_STATUS_TTL_MS};
use crate::clock;
use crate::manifest::{CACHE_NAMESPACE, ID, REFRESH_TOPIC, SLOT_ID};

fn seed_cache(host: &FakeHost, key: &str, fetched_ms: u64, value: Value) {
    host.store
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert((CACHE_NAMESPACE.to_owned(), key.to_owned()), json!({
            "fetched_ms": fetched_ms,
            "value": value,
        }));
}

fn call_count(host: &FakeHost, needle: &str) -> usize {
    host.calls
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|entry| entry.as_str() == needle)
        .count()
}

fn slot_events(host: &FakeHost) -> Vec<UiSlotUpdatedEvent> {
    host.emitted
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .iter()
        .filter(|(topic, _)| topic == topics::UI_SLOT_UPDATED)
        .filter_map(|(_, data)| serde_json::from_value(data.clone()).ok())
        .collect()
}

#[test]
fn git_status_is_skipped_on_files_agents_and_extension_tabs() {
    let mut host = host();
    host.respond(
        "service.ui.shell",
        "list_extensions",
        json!({"drawer_tabs":[{"id":"preview","label":"Preview","icon":"eye","slot":"drawer:preview"}]}),
    );
    host.respond(
        services::RUNTIMES,
        "compute_status",
        json!({"session_id":"sess-1","runtime_id":"remote","state":"awake","can_sleep":true,"can_pull_changes":true}),
    );
    host.respond(services::RUNTIMES, "remote_git_status", status());
    for drawer in ["files", "agents", "preview"] {
        host.seed_studio(json!({"selected_session_id":"sess-1","drawer":drawer}));
        let _ = render(&host);
        assert_eq!(call_count(&host, "service.projects.git_status"), 0, "tab {drawer}");
        assert_eq!(call_count(&host, "service.runtimes.remote_git_status"), 0, "tab {drawer}");
    }
}

#[test]
fn swr_paints_cached_status_immediately_and_emits_scoped_slot_update_only_on_change() {
    let mut host = host();
    host.timer_enabled = true;
    host.seed_studio(json!({"selected_session_id":"sess-1","drawer":"changes"}));
    let stale_git_ms = clock::now_ms().saturating_sub(GIT_STATUS_TTL_MS + 1_000);
    let stale_compute_ms = clock::now_ms().saturating_sub(COMPUTE_STATUS_TTL_MS + 1_000);
    let initial_compute = json!({
        "session_id": "sess-1",
        "runtime_id": "remote",
        "state": "waking",
        "tier": "container",
        "can_sleep": false,
        "can_pull_changes": false
    });
    seed_cache(&host, &cache::local_git_key("nacho"), stale_git_ms, status());
    seed_cache(
        &host,
        &cache::compute_key("sess-1"),
        stale_compute_ms,
        initial_compute.clone(),
    );
    *host.compute.lock().expect("compute") = initial_compute;

    let tree = render(&host);
    super::assert_compute_summary(&tree, "Container", "Waking", None);
    assert!(tree.contains("+12"));
    assert_eq!(call_count(&host, "service.projects.git_status"), 0);
    assert_eq!(call_count(&host, "service.runtimes.compute_status"), 0);

    let scheduled = host.timers.lock().expect("timers").clone();
    assert!(scheduled.iter().any(|t| t["payload"]["kind"] == "local_git"));
    assert!(scheduled.iter().any(|t| t["payload"]["kind"] == "compute"));

    for timer in &scheduled {
        block_on(api::handle_event(&host, REFRESH_TOPIC, timer["payload"].clone()))
            .expect("refresh unchanged");
    }
    assert!(slot_events(&host).is_empty());

    *host.status.lock().expect("status") = json!({
        "is_repo": true,
        "branch": "main",
        "files": [
            {"path":"src/main.rs","status":"M","additions":20,"deletions":4},
            {"path":"src/lib.rs","status":"M","additions":5,"deletions":0}
        ],
        "total_additions": 25,
        "total_deletions": 4
    });
    let git_timer = scheduled
        .iter()
        .find(|t| t["payload"]["kind"] == "local_git")
        .expect("git timer");
    block_on(api::handle_event(&host, REFRESH_TOPIC, git_timer["payload"].clone()))
        .expect("refresh changed");

    let events = slot_events(&host);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].plugin_id.as_deref(), Some(ID));
    assert_eq!(events[0].slot_id.as_deref(), Some(SLOT_ID));
    assert_eq!(events[0].session_id.as_deref(), Some("sess-1"));

    host.calls.lock().expect("calls").clear();
    let fresh_tree = render(&host);
    assert!(fresh_tree.contains("+25"));
    assert_eq!(call_count(&host, "service.projects.git_status"), 0);
}

#[test]
fn explicit_refresh_bypasses_fresh_cache_and_forces_live_fetch() {
    let mut host = host();
    host.timer_enabled = true;
    host.seed_studio(json!({"selected_session_id":"sess-1","drawer":"changes"}));
    let fresh_ms = clock::now_ms();
    seed_cache(&host, &cache::local_git_key("nacho"), fresh_ms, status());
    seed_cache(
        &host,
        &cache::compute_key("sess-1"),
        fresh_ms,
        json!({"session_id":"sess-1","state":"none"}),
    );

    let cached_tree = render(&host);
    assert!(cached_tree.contains("+12"));
    assert_eq!(call_count(&host, "service.projects.git_status"), 0);
    assert_eq!(call_count(&host, "service.runtimes.compute_status"), 0);

    *host.status.lock().expect("status") = json!({
        "is_repo": true,
        "branch": "main",
        "files": [{"path":"src/main.rs","status":"M","additions":99,"deletions":1}],
        "total_additions": 99,
        "total_deletions": 1
    });
    let refreshed = action(&host, "refresh", json!({"session_id":"sess-1"}));
    assert!(refreshed.ok);
    assert_eq!(call_count(&host, "service.projects.git_status"), 1);
    assert_eq!(call_count(&host, "service.runtimes.compute_status"), 1);
    assert!(!slot_events(&host).is_empty());

    let updated_tree = render(&host);
    assert!(updated_tree.contains("+99"));
}

#[test]
fn drawer_context_fans_out_reads_via_call_parallel_and_unmount_cancels_timers() {
    let mut host = host();
    host.timer_enabled = true;
    host.parallel_enabled = true;
    host.seed_studio(json!({"selected_session_id":"sess-1","drawer":"changes"}));

    let tree = render(&host);
    assert!(tree.contains("Loading workspace changes"));
    assert!(call_count(&host, "service.kernel_control.call_parallel") >= 1);
    assert!(!host.timers.lock().expect("timers").is_empty());

    block_on(api::unmount(&host)).expect("unmount");
    assert_eq!(call_count(&host, "service.timer.cancel_owner"), 1);
    assert!(host.timers.lock().expect("timers").is_empty());
}

#[test]
fn initial_local_compute_refresh_caches_without_spurious_slot_update() {
    let mut host = host();
    host.timer_enabled = true;
    host.seed_studio(json!({"selected_session_id":"sess-local","drawer":"changes"}));
    *host.compute.lock().expect("compute") = json!({
        "session_id": "sess-local",
        "runtime_id": "local",
        "state": "none",
        "can_sleep": false,
        "can_pull_changes": false
    });

    let _ = render(&host);
    let compute_timer = host
        .timers
        .lock()
        .expect("timers")
        .iter()
        .find(|t| t["payload"]["kind"] == "compute")
        .cloned()
        .expect("compute timer");
    block_on(api::handle_event(
        &host,
        REFRESH_TOPIC,
        compute_timer["payload"].clone(),
    ))
    .expect("refresh local compute");
    assert!(slot_events(&host).is_empty());
}
