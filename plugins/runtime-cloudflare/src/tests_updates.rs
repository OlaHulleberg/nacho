use super::*;
use crate::manifest::{
    CLEAR_UPDATE_NOTICE_TOPIC, SIDEBAR_FOOTER_COMPACT_SLOT, SIDEBAR_FOOTER_SLOT,
    SIDEBAR_UPDATES_COMPACT_ID, SIDEBAR_UPDATES_ID,
};
use crate::sidebar_ui::{WorkerUpdatePhase, WorkerUpdateState};
use nacho_contracts::ui::UiSurface;

fn set_config(host: &FakeHost, cfg: CloudflareConfig) {
    host.store.lock().unwrap_or_else(|e| e.into_inner()).insert(
        ("runtime_cf".to_owned(), "config".to_owned()),
        serde_json::to_value(cfg).expect("config"),
    );
}

fn render_slot(host: &FakeHost, slot: &str) -> Value {
    dispatch(host, "render_ui", json!({ "slot": slot })).expect("render_ui")
}

#[test]
fn sidebar_strip_returns_null_when_disconnected_or_up_to_date() {
    let disconnected = FakeHost::default();
    assert!(render_slot(&disconnected, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&disconnected, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());

    let current = with_config();
    assert!(render_slot(&current, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&current, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());
}

#[test]
fn sidebar_strip_renders_outdated_and_updating_states() {
    let host = FakeHost::default();
    set_config(
        &host,
        CloudflareConfig {
            worker_api: 4,
            ..config()
        },
    );

    let outdated = render_slot(&host, SIDEBAR_FOOTER_SLOT);
    let surface: UiSurface = decode(outdated.clone()).expect("surface");
    assert_eq!(surface.id, SIDEBAR_UPDATES_ID);
    let text = outdated.to_string();
    assert!(text.contains("Cloud worker update"));
    assert!(text.contains("v4 → v5"));
    assert!(text.contains("update_worker"));
    assert!(text.contains("dismiss_worker_update"));

    let compact = render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT);
    let compact_surface: UiSurface = decode(compact.clone()).expect("compact surface");
    assert_eq!(compact_surface.id, SIDEBAR_UPDATES_COMPACT_ID);
    assert!(compact.to_string().contains("upload"));

    block_on(crate::update::mark_updating(&host));
    let updating = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(updating.contains("Updating worker…"));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("spinner")
    );
}

#[test]
fn sidebar_strip_renders_failed_and_succeeded_states_and_clears_notice() {
    let host = with_config();
    block_on(crate::update::mark_failed(
        &host,
        "Cloudflare API returned 503",
    ));
    let failed = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(failed.contains("Cloud worker update failed"));
    assert!(failed.contains("Cloudflare API returned 503"));
    assert!(failed.contains("Retry"));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("alert-circle")
    );

    block_on(crate::update::mark_succeeded(&host));
    let ok = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(ok.contains("Cloud worker updated"));
    assert!(host.calls().contains(&"service.timer.schedule".to_owned()));
    assert!(
        render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT)
            .to_string()
            .contains("check-circle")
    );

    block_on(api::handle_event(&host, CLEAR_UPDATE_NOTICE_TOPIC)).expect("clear notice");
    assert!(render_slot(&host, SIDEBAR_FOOTER_SLOT).is_null());
}

#[test]
fn dismiss_hides_outdated_worker_strip_and_legacy_version_uses_friendly_subtitle() {
    let host = FakeHost::default();
    set_config(
        &host,
        CloudflareConfig {
            worker_api: 0,
            ..config()
        },
    );
    let outdated = render_slot(&host, SIDEBAR_FOOTER_SLOT).to_string();
    assert!(outdated.contains("Newer Nacho runtime available"));

    let dismiss = ui_action(&host, "dismiss_worker_update");
    assert!(dismiss.ok);
    assert!(render_slot(&host, SIDEBAR_FOOTER_SLOT).is_null());
    assert!(render_slot(&host, SIDEBAR_FOOTER_COMPACT_SLOT).is_null());
}

#[test]
fn mount_registers_sidebar_slots_and_resets_stale_updating_and_unmount_cleans_up() {
    let host = with_config();
    block_on(crate::update::save_update_state(
        &host,
        &WorkerUpdateState {
            phase: WorkerUpdatePhase::Updating,
            message: None,
            dismissed_required_api: None,
        },
    ))
    .expect("save state");
    block_on(api::mount(&host)).expect("mount");
    assert!(
        host.calls()
            .contains(&"service.ui.shell.register_slot_provider".to_owned())
    );
    let st = block_on(crate::update::load_update_state(&host));
    assert_eq!(st.phase, WorkerUpdatePhase::Idle);

    block_on(api::unmount(&host)).expect("unmount");
    assert!(
        host.calls()
            .contains(&"service.timer.cancel_owner".to_owned())
    );
    assert!(
        host.calls()
            .contains(&"service.ui.shell.unregister_plugin".to_owned())
    );
}
