use super::Worker;
use nacho_contracts::decision::DecisionKind;
use serde_json::{Value, json};

fn pending() -> Value {
    json!({
        "id":"decision:abc", "status":"pending",
        "request":{
            "session_id":"child","root_session_id":"t","title":"Proceed?",
            "handler":{"service":"service.secret","method":"resolve"},
            "kind":{"kind":"approval","actions":[
                {"id":"once","label":"Allow once"},
                {"id":"deny","label":"Deny","accepted":false},
                {"id":"link","label":"Open","ui_action":{"service":"service.ui","action_id":"link"}}
            ]}
        }
    })
}

#[tokio::test]
async fn only_actionable_approvals_for_the_requested_root_are_exposed() {
    let worker = Worker::new().await;
    let mut wrong_root = pending();
    wrong_root["request"]["root_session_id"] = json!("elsewhere");
    let mut questionnaire = pending();
    questionnaire["request"]["kind"] = json!({"kind":"questionnaire","steps":[]});
    let mut busy = pending();
    busy["status"] = json!("dispatching");
    let serve = async {
        let request = worker
            .request("POST /sessions/t/service/service.decisions/list")
            .await;
        assert_eq!(
            request.body,
            json!({"session_id":"t","include_resolved":false})
        );
        request
            .json(json!({"decisions":[wrong_root,questionnaire,busy,pending()]}))
            .await;
    };
    let (result, ()) = tokio::join!(worker.client.approvals("t"), serve);
    let decisions = result.unwrap();
    assert_eq!(decisions.len(), 1);
    assert!(decisions[0].request.handler.is_none());
    let DecisionKind::Approval { actions } = &decisions[0].request.kind else {
        panic!("not approval");
    };
    assert_eq!(actions.len(), 2);
    assert_eq!(actions[0].id, "once");
    assert!(!actions[1].accepted);
}

#[tokio::test]
async fn resolve_uses_decision_dispatch_and_checks_result_including_rejection() {
    let worker = Worker::new().await;
    for ok in [true, false] {
        let serve = async {
            let request = worker.request("POST /sessions/t/ui/action").await;
            assert_eq!(
                request.body,
                json!({
                    "service":"service.decisions", "plugin_id":"nacho.decisions","surface_id":"",
                    "action_id":"resolve", "payload":{"request_id":"decision:abc","action_id":"deny","answers":[]}
                })
            );
            request
                .json(json!({"ok":ok,"data":{"id":"decision:abc","status":"rejected"}}))
                .await;
        };
        let (result, ()) = tokio::join!(
            worker.client.resolve_approval("t", "decision:abc", "deny"),
            serve
        );
        assert_eq!(result.is_ok(), ok);
    }
}
