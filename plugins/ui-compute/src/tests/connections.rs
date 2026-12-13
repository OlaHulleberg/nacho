use super::*;
use crate::auth_actions;
use crate::connection::Contact;
use crate::state::{self, ActiveSheet, ComputeUiState};

fn render(host: &MockHost, service: &str) -> String {
    block_on(api::dispatch(host, service, "render_ui", Value::Null))
        .unwrap()
        .to_string()
}

#[test]
fn zero_models_offers_setup_without_counting_discovery_as_ready() {
    let mut host = MockHost::full();
    host.providers.as_mut().unwrap().providers[0].models.clear();
    host.acp.as_mut().unwrap().hosts[0].enabled = false;
    let page = render(&host, UI_SERVICE);
    assert!(page.contains("Needs a model"));
    assert!(page.contains("agents-connect-model"));
    assert!(page.contains("0 ready · 2 discovered"));
    assert!(page.contains("Enable VM Host below"));
    dispatch_ui_action(&host, "toggle_expand_agent", json!({"id":"engine"}));
    assert!(render(&host, UI_SERVICE).contains("Model API One"));
    host.providers = None;
    let fallback = render(&host, UI_SERVICE);
    assert!(!fallback.contains("agents-connect-model"));
    assert!(fallback.contains("Enable a model provider"));
}

fn static_host() -> MockHost {
    let mut acp = sample_acp();
    acp.active_host_id = "http".to_owned();
    let host = &mut acp.hosts[1];
    host.readiness = AcpHostReadiness::Ready;
    host.config_fields
        .push(nacho_contracts::acp_remote::AcpConfigField {
            key: "endpoint_url".to_owned(),
            label: "Proxy URL".to_owned(),
            placeholder: "address".to_owned(),
            secret: false,
            action: "save".to_owned(),
            current_value: Some("http://localhost:19412".to_owned()),
        });
    MockHost::new(None, Some(acp))
}

#[test]
fn a_saved_host_requires_evidence_and_changes_invalidate_it() {
    let mut host = static_host();
    let view = block_on(model::load(&host));
    let active = view.active_acp_host().unwrap();
    assert!(!view.find_row("host:http").unwrap().connected);
    assert!(view.active_host_ready());
    let mut ui = ComputeUiState::default();
    for (contact, label, connected) in [
        (Contact::Unreachable, "Unreachable", false),
        (Contact::Reachable, "Reachable", true),
        (Contact::Saved, "Saved", false),
        (Contact::Reachable, "Reachable", true),
    ] {
        ui.record_contact(active, contact);
        block_on(state::save(&host, &ui)).unwrap();
        let current = block_on(model::load(&host));
        let row = current.find_row("host:http").unwrap();
        assert_eq!(row.connected, connected);
        assert!(row.subtitle.contains(label));
        assert_eq!(current.ready_agent_count(), 0);
    }
    host.acp.as_mut().unwrap().hosts[1].config_fields[0].current_value =
        Some("https://other.example.com".to_owned());
    assert!(
        !block_on(model::load(&host))
            .find_row("host:http")
            .unwrap()
            .connected
    );
}

#[test]
fn old_banner_and_other_host_auth_cannot_override_live_status() {
    let mut host = MockHost::full();
    let acp = host.acp.as_mut().unwrap();
    acp.auth_statuses.insert(
        0,
        AcpAuthStatus {
            harness_id: "alpha".to_owned(),
            host_id: "other".to_owned(),
            state: AcpAuthState::SignedIn,
            ..Default::default()
        },
    );
    let ui: ComputeUiState =
        serde_json::from_value(json!({"banner":"Signed in · 9 models","expanded_agent":"alpha"}))
            .unwrap();
    block_on(state::save(&host, &ui)).unwrap();
    let page = render(&host, UI_SERVICE);
    assert!(!page.contains("9 models"));
    assert!(page.contains("Signed out"));
    assert!(page.contains("1 ready · 2 discovered"));
}

fn starting(host: &MockHost) -> ComputeUiState {
    let mut ui = block_on(state::load(host));
    ui.replace_sheet(Some(ActiveSheet::HarnessAuth {
        harness_id: "alpha".to_owned(),
        attempt: None,
        error: None,
    }));
    block_on(state::save(host, &ui)).unwrap();
    ui
}

#[test]
fn pending_cancel_and_identical_retry_ignore_late_results() {
    let host = MockHost::full();
    let first = starting(&host);
    let overlay = render(&host, OVERLAY_SERVICE);
    assert!(overlay.contains("Cancel"));
    assert!(overlay.contains("Close"));
    assert!(overlay.contains("compute-code-alpha"));
    dispatch_ui_action(&host, "close_sheet", Value::Null);
    let retry = starting(&host);
    let result =
        serde_json::from_value(sample_pending_attempt(&json!({"harness_id":"alpha"}))).unwrap();
    block_on(auth_actions::finish_attempt(&host, &first, Ok(result))).unwrap();
    assert_eq!(block_on(state::load(&host)), retry);
    dispatch_ui_action(&host, "close_sheet", Value::Null);
    let success = serde_json::from_value(sample_signed_in_attempt()).unwrap();
    block_on(auth_actions::finish_attempt(&host, &retry, Ok(success))).unwrap();
    assert!(block_on(state::load(&host)).active_sheet.is_none());
}

#[test]
fn transport_errors_offer_host_repair_without_echoing_input() {
    let host = static_host();
    let ui = starting(&host);
    let err = HostError::new(
        "failed",
        "error sending request for url (https://user:private@example.com/secret?token=private)",
    );
    block_on(auth_actions::finish_attempt(&host, &ui, Err(err))).unwrap();
    let overlay = render(&host, OVERLAY_SERVICE);
    for label in [
        "Could not reach Custom host",
        "Edit host",
        "Connection details",
        "Try again",
    ] {
        assert!(overlay.contains(label));
    }
    assert!(!overlay.contains("private"));
    assert!(render(&host, UI_SERVICE).contains("Saved · Unreachable"));
    dispatch_ui_action(&host, "open_provider", json!({"key":"host:http"}));
    let edit = render(&host, OVERLAY_SERVICE);
    assert!(edit.contains("Save Proxy URL"));
    assert!(edit.contains("https://proxy.example.com"));
}

#[test]
fn endpoint_diagnostics_omit_user_info_paths_and_queries() {
    let mut host = static_host();
    let active = &mut host.acp.as_mut().unwrap().hosts[1];
    let address = "https://user:private@proxy.example.com:8443/private?secret=private";
    active.config_fields[0].current_value = Some(address.to_owned());
    active.status_detail = Some(address.to_owned());
    assert_eq!(
        crate::connection::host_origin(active).as_deref(),
        Some("https://proxy.example.com:8443")
    );
    dispatch_ui_action(&host, "open_provider", json!({"key":"host:http"}));
    assert!(!render(&host, OVERLAY_SERVICE).contains("private"));
    assert!(!render(&host, UI_SERVICE).contains("private"));
}

#[test]
fn only_an_auth_result_after_an_edit_can_restore_readiness() {
    let mut host = static_host();
    let acp = host.acp.as_mut().unwrap();
    let mut ui = ComputeUiState::default();
    ui.record_contact(&acp.hosts[1], Contact::Saved);
    acp.auth_statuses[0].host_id = "http".to_owned();
    acp.auth_statuses[0].state = AcpAuthState::SignedIn;
    acp.auth_statuses[0].checked_at_ms = Some(1);
    block_on(state::save(&host, &ui)).unwrap();
    assert_eq!(block_on(model::load(&host)).ready_agent_count(), 0);
    std::thread::sleep(std::time::Duration::from_millis(2));
    host.acp.as_mut().unwrap().auth_statuses[0].checked_at_ms = Some(state::now_epoch_ms());
    assert_eq!(block_on(model::load(&host)).ready_agent_count(), 1);
}
