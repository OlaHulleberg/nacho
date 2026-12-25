use super::*;
use nacho_contracts::ui::{ButtonVariant, UiNode, UiSurface, find_ui_node};

pub(super) fn card_action(
    host: &DecisionHost,
    request: &str,
    label: &str,
    style: ButtonVariant,
) -> UiActionReq {
    let surface: UiSurface = serde_json::from_value(render(host, "composer_top")).unwrap();
    find_ui_node(&surface.root, &|node| {
        let UiNode::ActionButton {
            id,
            label: Some(text),
            service,
            plugin_id,
            action_id,
            payload,
            variant,
            field_ids,
            disabled: false,
            ..
        } = node
        else {
            return None;
        };
        if text != label || payload["request_id"] != request {
            return None;
        }
        assert_eq!(service, services::DECISIONS);
        assert_eq!(plugin_id, crate::manifest::ID);
        assert_eq!(action_id, "resolve");
        assert_eq!(*variant, style);
        assert!(field_ids.is_empty());
        Some(UiActionReq {
            surface_id: id.clone(),
            service: service.clone(),
            plugin_id: plugin_id.clone(),
            action_id: action_id.clone(),
            payload: payload.clone(),
        })
    })
    .expect("Missing decision action")
}

fn click(host: &DecisionHost, action: &UiActionReq) -> Value {
    run(api::dispatch(
        host,
        services::DECISIONS,
        "ui_action",
        json!(action),
    ))
    .unwrap()
}

#[test]
fn external_approvals_resolve_only_the_bound_request_without_running_a_followup() {
    let host = DecisionHost::default();
    let call = |session: &str, request: &str, action: &str| {
        run(api::dispatch(
            &host,
            services::DECISIONS,
            "external",
            json!({"session_id":session,"params":{"action":action,"request_id":request,"dialog":{
            "title":"Tool approval","summary":"Edit notes","kind":{"kind":"approval","actions":[
                {"id":"always","style":"primary","label":"Allow Always"},
                {"id":"once","style":"secondary","label":"Allow Once"},
                {"id":"deny","accepted":false,"label":"Decline"}]}}}}),
        ))
    };
    assert_eq!(call("s1", "wire1", "create").unwrap()["status"], "pending");
    assert!(call("s2", "wire1", "status").is_err());
    assert_eq!(call("s1", "wire1", "create").unwrap()["status"], "pending");
    let always = card_action(
        &host,
        "external-wire1",
        "Allow Always",
        ButtonVariant::Primary,
    );
    let once = card_action(
        &host,
        "external-wire1",
        "Allow Once",
        ButtonVariant::Secondary,
    );
    assert_eq!(click(&host, &always)["ok"], true);
    assert_eq!(click(&host, &once)["ok"], false);
    assert_eq!(
        call("s1", "wire1", "status").unwrap()["action_id"],
        "always"
    );
    call("s1", "wire-once", "create").unwrap();
    let once = card_action(
        &host,
        "external-wire-once",
        "Allow Once",
        ButtonVariant::Secondary,
    );
    assert_eq!(click(&host, &once)["ok"], true);
    assert_eq!(
        call("s1", "wire-once", "status").unwrap()["action_id"],
        "once"
    );
    call("s1", "wire2", "create").unwrap();
    assert_eq!(
        call("s1", "wire2", "cancel").unwrap()["status"],
        "cancelled"
    );
    assert!(host.sent_threads.lock().unwrap().is_empty());
    assert!(host.handler_calls.lock().unwrap().is_empty());
}

#[test]
fn external_questions_allow_explicit_dismissal_without_answering_other_requests() {
    let host = DecisionHost::default();
    let call = |request: &str, action: &str| {
        run(api::dispatch(
            &host,
            services::DECISIONS,
            "external",
            json!({"session_id":"s1","params":{"action":action,"request_id":request,"dialog":{
            "title":"Question","kind":{"kind":"questionnaire","steps":[
                {"id":"q","title":"Choose","input":{"type":"text"}}]}}}}),
        ))
        .unwrap()
    };
    assert_eq!(call("other", "create")["status"], "pending");
    for (action, status) in [("cancel", "cancelled"), ("decline", "rejected")] {
        assert_eq!(call(action, "create")["status"], "pending");
        let resolve = |choice: &str| {
            run(api::dispatch(
                &host,
                services::DECISIONS,
                "resolve",
                json!({"request_id":format!("external-{action}"),"action_id":choice}),
            ))
        };
        assert!(resolve("answer").is_err());
        if action == "decline" {
            let dismiss = card_action(&host, "external-decline", "Decline", ButtonVariant::Ghost);
            assert_eq!(click(&host, &dismiss)["ok"], true);
            assert_eq!(click(&host, &dismiss)["ok"], false);
        } else {
            assert_eq!(resolve(action).unwrap()["status"], status);
        }
        assert!(resolve(action).is_err());
        assert_eq!(call(action, "status")["status"], status);
        assert_eq!(call("other", "status")["status"], "pending");
    }
    assert!(host.loop_resolutions.lock().unwrap().is_empty());
    assert!(host.sent_threads.lock().unwrap().is_empty());
    assert!(host.handler_calls.lock().unwrap().is_empty());
}
