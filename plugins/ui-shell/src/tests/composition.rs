use super::*;

fn add(host: &FakeHost, slot: &str, id: &str, priority: i32, root: Value) {
    call_shell(
        host,
        "register_slot_surface",
        json!({"id":id, "plugin_id":"test", "slot":slot, "priority":priority, "root":root}),
    );
}

fn children(host: &FakeHost) -> serde_json::Result<Vec<Value>> {
    let result = call_shell(host, "render_ui", Value::Null);
    serde_json::from_value(result["root"]["children"].clone())
}

#[test]
fn stage_preserves_composer_dictation_from_slot_provider() {
    let host = FakeHost::default();
    let target = json!({"service":"test.voice", "action_id":"transcribe"});
    add(
        &host,
        "center_stage",
        "main",
        0,
        json!({
            "type":"composer", "field_id":"prompt", "action_id":"send",
            "dictation":{"transcribe":target}
        }),
    );
    let stage = &children(&host).unwrap()[0];
    let action = &stage["children"][0]["dictation"]["transcribe"];
    assert_eq!(action["service"], target["service"]);
    assert_eq!(action["action_id"], target["action_id"]);
}
