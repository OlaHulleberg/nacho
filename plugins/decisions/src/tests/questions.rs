use super::*;

fn event(host: &DecisionHost, session: &str, event: Value) {
    run(api::on_event(
        host,
        nacho_contracts::topics::AGENT_QUESTION,
        json!({"session_id":session,"event":event}),
    ))
    .unwrap();
}

fn ask(host: &DecisionHost, mode: &str) {
    event(
        host,
        "s1",
        json!({
            "type":"question","turn_id":7,"id":"question-demo","delivery":mode,
            "steps":[{"id":"q0","title":"Ship now?","input":{
                "type":"single_choice","allow_text":true,
                "options":[{"id":"o0","label":"Later"}]
            }}]
        }),
    );
}

fn submit(host: &DecisionHost) -> Value {
    ui_action(
        host,
        "next_step",
        json!({"request_id":"question-demo","step_id":"q0"}),
    )
}

#[test]
fn choice_uses_existing_followup_queue_once() {
    let host = DecisionHost::default();
    ask(&host, "follow_up");
    assert!(
        render(&host, "composer_top")
            .to_string()
            .contains("Ship now?")
    );
    assert_eq!(select(&host, "question-demo", "q0", "o0")["ok"], true);
    assert_eq!(submit(&host)["ok"], true);
    assert_eq!(submit(&host)["ok"], false);
    assert!(render(&host, "composer_top").is_null());
    let sent = host.replies.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["op"]["mode"], "steer");
    assert_eq!(sent[0]["op"]["content"], "Later");
    assert_eq!(sent[0]["op"]["id"], "question-demo");
}

#[test]
fn custom_answer_returns_only_to_blocked_request() {
    let host = DecisionHost::default();
    ask(&host, "blocking");
    assert_eq!(select(&host, "question-demo", "q0", "")["ok"], true);
    assert_eq!(submit(&host)["ok"], false);
    let field = "decision-question-demo-q0";
    assert!(render(&host, "composer_top").to_string().contains(field));
    let result = ui_action(
        &host,
        "submit_text:question-demo",
        json!({
            "field_id":field, "text":"Next week"
        }),
    );
    assert_eq!(result["ok"], true);
    let sent = host.replies.lock().unwrap();
    assert_eq!(
        sent.as_slice(),
        &[json!({
            "session_id":"s1","turn_id":7,"id":"question-demo","answers":{"q0":"Next week"},
            "prompt":"","images":[]
        })]
    );
    assert!(host.sent_threads.lock().unwrap().is_empty());
}

#[test]
fn close_only_dismisses_matching_pending_question() {
    let host = DecisionHost::default();
    ask(&host, "blocking");
    let close = |sid, turn| {
        event(
            &host,
            sid,
            json!({
                "type":"question_closed","id":"question-demo","turn_id":turn
            }),
        )
    };
    close("s2", 7);
    close("s1", 6);
    assert!(!render(&host, "composer_top").is_null());
    close("s1", 7);
    assert!(render(&host, "composer_top").is_null());
    assert_eq!(submit(&host)["ok"], false);
    assert!(host.replies.lock().unwrap().is_empty());
}

#[test]
fn choice_and_final_exit_previews_do_not_answer_the_question() {
    use nacho_contracts::ui::{UiNode, UiPreview, UiSurface, find_ui_node};

    let host = DecisionHost::default();
    ask(&host, "blocking");
    let surface: UiSurface = serde_json::from_value(render(&host, "composer_top")).unwrap();
    let mut request = UiActionReq {
        surface_id: "decision-option-question-demo-q0-o0".into(),
        plugin_id: "nacho.decisions".into(),
        service: services::DECISIONS.into(),
        action_id: "select_option".into(),
        payload: Value::Null,
    };
    let preview = UiPreview::capture(&surface.root, &request).unwrap();
    let selected = find_ui_node(&surface.root, &|node| preview.project(node)).unwrap();
    assert!(matches!(selected, UiNode::Box { .. }));
    assert!(UiPreview::exit(&surface.root, &request).is_none());
    request.action_id = "next_step".into();
    request.surface_id = "decision-next-question-demo".into();
    assert!(UiPreview::exit(&surface.root, &request).is_some());
    request.surface_id = "decision-next-other".into();
    assert!(UiPreview::exit(&surface.root, &request).is_none());
    assert!(host.replies.lock().unwrap().is_empty());
    assert_eq!(submit(&host)["ok"], false);
}

#[test]
fn dismissed_blocking_question_releases_peer_but_followup_stays_silent() {
    for (mode, action) in [
        ("blocking", "cancel"),
        ("blocking", "decline"),
        ("follow_up", "cancel"),
    ] {
        let host = DecisionHost::default();
        ask(&host, mode);
        let dismiss = || {
            run(api::dispatch(
                &host,
                services::DECISIONS,
                "resolve",
                json!({"request_id":"question-demo","action_id":action}),
            ))
        };
        let result = if action == "decline" {
            let button = super::cards::card_action(
                &host,
                "question-demo",
                "Decline",
                nacho_contracts::ui::ButtonVariant::Ghost,
            );
            let response = ui_action(&host, &button.action_id, button.payload);
            assert_eq!(response["ok"], true);
            response["data"].clone()
        } else {
            dismiss().unwrap()
        };
        assert_eq!(
            result["status"],
            if action == "cancel" {
                "cancelled"
            } else {
                "rejected"
            }
        );
        assert!(dismiss().is_err());
        let sent = host.replies.lock().unwrap();
        if mode == "blocking" {
            assert_eq!(
                sent.as_slice(),
                &[json!({
                    "session_id":"s1","turn_id":7,"id":"question-demo","answers":{},
                    "prompt":"","images":[]
                })]
            );
        } else {
            assert!(sent.is_empty());
        }
    }
}

#[test]
fn local_custom_answer_reaches_blocked_request_once() {
    use nacho_contracts::ui::{Forms, LOCAL_FORM, LocalForm, UiNode, find_ui_node};

    let host = DecisionHost::default();
    ask(&host, "blocking");
    let surface = render(&host, "composer_top");
    let card = &surface["root"]["children"][0]["children"][0];
    let form: LocalForm = serde_json::from_value(card["style"]["local_form"].clone()).unwrap();
    let children: Vec<UiNode> = serde_json::from_value(card["children"].clone()).unwrap();
    let mut forms = Forms::default();
    forms.render(&form, &children).unwrap();
    let mut req = UiActionReq {
        surface_id: "decision-option-question-demo-q0-".into(),
        plugin_id: form.next_id.clone(),
        service: LOCAL_FORM.into(),
        action_id: "q0".into(),
        payload: Value::Null,
    };
    assert!(forms.handle(&req).unwrap().is_none());
    let view = forms.render(&form, &children).unwrap();
    let field = view
        .iter()
        .find_map(|node| {
            find_ui_node(node, &|item| match item {
                UiNode::TextInput {
                    field_id, service, ..
                } if service == LOCAL_FORM => Some(field_id.clone()),
                _ => None,
            })
        })
        .unwrap();
    assert_eq!(field, "decision-question-demo-q0");
    req.surface_id = field;
    req.payload = json!({"text":" "});
    assert!(forms.handle(&req).is_err());
    assert!(host.replies.lock().unwrap().is_empty());
    req.payload = json!({"text":" Next week "});
    let submit = forms.handle(&req).unwrap().unwrap();
    assert!(forms.handle(&req).unwrap().is_none());
    let result = ui_action(&host, &submit.action_id, submit.payload);
    assert_eq!(result["ok"], true);
    let replies = host.replies.lock().unwrap();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["answers"], json!({"q0": "Next week"}));
}
