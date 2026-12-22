use super::*;

fn add(host: &FakeHost, slot: &str, id: &str, priority: i32, root: Value) {
    call_shell(
        host,
        "register_slot_surface",
        json!({"id":id, "plugin_id":"test", "slot":slot, "priority":priority, "root":root}),
    );
}

fn overlay(id: &str) -> Value {
    json!({
        "type":"overlay", "id":id, "dim_backdrop":true,
        "dismiss":{"action_id":"close", "service":"test", "payload":id},
        "children":[text_node(id)]
    })
}

fn children(host: &FakeHost) -> serde_json::Result<Vec<Value>> {
    let result = call_shell(host, "render_ui", Value::Null);
    serde_json::from_value(result["root"]["children"].clone())
}

#[test]
fn focus_keeps_topmost_dismissal_order_without_duplicate_or_empty_scrims() {
    let host = FakeHost::default();
    add(
        &host,
        "left_rail",
        "rail",
        0,
        json!({
            "type":"box", "children":[text_node("rail"),overlay("search")]
        }),
    );
    add(&host, "center_stage", "main", 0, json!(text_node("main")));
    add(&host, "overlay", "top", 5, overlay("second"));
    add(&host, "overlay", "low", 2, overlay("first"));
    add(&host, "overlay", "duplicate", 1, overlay("second"));
    add(
        &host,
        "overlay",
        "empty",
        6,
        json!({"type":"overlay","id":"empty","dim_backdrop":true}),
    );
    for focus in [false, true] {
        if focus {
            action(&host, "toggle_focus", Value::Null);
        }
        let nodes = children(&host).unwrap();
        let start = if focus { 1 } else { 2 };
        assert_eq!(nodes.len(), start + 3);
        let dismissals: Vec<_> = nodes[start..]
            .iter()
            .map(|n| &n["dismiss"]["payload"])
            .collect();
        assert_eq!(dismissals, ["first", "second", "search"]);
        assert!(!nodes[0].to_string().contains("search"));
    }
}

#[test]
fn rail_and_stage_keep_geometry_and_identity_across_layout_changes() {
    let host = FakeHost::default();
    add(
        &host,
        "left_rail",
        "rail",
        0,
        json!({"type":"box","style":{"full_height":true}}),
    );
    add(&host, "left_rail", "extra", 5, json!(text_node("footer")));
    add(
        &host,
        "center_stage",
        "main",
        0,
        json!({
            "type":"box","children":[{"type":"box","style":{"height":52,"axis":"horizontal","window_region":"drag"}}]
        }),
    );
    add(&host, "status_bar", "bar", 0, json!(text_node("ready")));
    for width in [252, 48, 252] {
        let nodes = children(&host).unwrap();
        assert_eq!(nodes[0]["style"]["width"], width);
        assert_eq!(nodes[0]["style"]["resize_width"].is_object(), width == 252);
        assert!(nodes[0]["children"][0]["style"]["width"].is_null());
        assert_eq!(nodes[0]["children"][1]["value"], "footer");
        assert_eq!(nodes[1]["style"]["key"], "shell-stage-chat");
        assert_eq!(nodes[1]["style"]["layout_transition"]["duration_ms"], 210);
        assert_eq!(
            nodes[1]["children"][0]["children"][0]["style"]["height"],
            46
        );
        assert_eq!(nodes[1]["children"][1]["value"], "ready");
        action(&host, "toggle_sidebar", Value::Null);
    }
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

#[test]
fn expanded_rail_restores_bounded_width_across_collapse_and_focus() {
    let host = FakeHost::default();
    add(
        &host,
        "left_rail",
        "rail",
        0,
        json!({"type":"box","style":{"width":252,"full_height":true}}),
    );
    add(&host, "center_stage", "main", 0, json!(text_node("main")));
    let style = || children(&host).unwrap()[0]["style"].clone();
    let spec = &style()["resize_width"];
    assert_eq!(spec["default_px"], 252);
    let resize = spec["on_resize"]["action_id"].as_str().unwrap();
    for (input, expected) in [(0, 200), (999, 480), (312, 312)] {
        assert!(action(&host, resize, json!({"width":input})).ok);
        assert_eq!(style()["width"], expected);
    }
    assert!(!action(&host, resize, json!({"width":"bad"})).ok);
    action(&host, "toggle_sidebar", Value::Null);
    assert!(style()["resize_width"].is_null());
    action(&host, "toggle_sidebar", Value::Null);
    action(&host, "toggle_focus", Value::Null);
    assert_eq!(style()["key"], "shell-stage-chat");
    action(&host, "toggle_focus", Value::Null);
    assert_eq!(style()["width"], 312);
    assert_eq!(style()["resize_width"]["default_px"], 252);
}

#[test]
fn dynamic_surface_replaces_its_fallback_in_priority_then_id_order() {
    let host = FakeHost::default();
    for (id, priority) in [("z", 5), ("a", 5), ("body", 0), ("first", 1)] {
        add(&host, "center_stage", id, priority, json!(text_node(id)));
    }
    call_shell(
        &host,
        "register_slot_provider",
        json!({
            "id":"source","plugin_id":"test","service":"source","slot":"center_stage"
        }),
    );
    host.mock_render(
        "source",
        &UiSurface {
            id: "body".into(),
            plugin_id: "test".into(),
            service: "source".into(),
            priority: 5,
            root: text_node("title"),
        },
    );
    let stage = &children(&host).unwrap()[0];
    let main = &stage["children"];
    let nodes = call_shell(&host, "render_slot", json!({"slot":"center_stage"}));
    assert_eq!(main, &nodes["nodes"]);
    assert_eq!(
        main,
        &json!([
            text_node("first"),
            text_node("a"),
            text_node("title"),
            text_node("z")
        ])
    );
}

#[test]
fn centered_preview_moves_once_without_overwriting_submit_motion() {
    let host = FakeHost::default();
    let dock = json!({"key":"dock","layout_transition":{"duration_ms":320,"on_action":"submit"}});
    add(
        &host,
        "center_stage",
        "content",
        10,
        json!({
            "type":"box","children":[
                {
                    "type":"box","style":{"submit_preview":{
                        "service":"edit", "action_id":"submit", "field_id":"draft",
                        "text_id":"pending", "replacement":text_node("sent")
                    }},
                    "children":[{"type":"box","style":{"center_x":true}}]
                },
                {"type":"box","style":dock}
            ]
        }),
    );
    let stage = &children(&host).unwrap()[0];
    assert!(stage["style"]["layout_transition"].is_null());
    let columns = &stage["children"][0]["children"];
    let preview = &columns[0]["children"][0]["style"];
    assert_eq!(preview["key"], "shell-preview-draft");
    assert_eq!(preview["layout_transition"]["duration_ms"], 210);
    assert_eq!(
        columns[1]["style"]["layout_transition"],
        dock["layout_transition"]
    );
    action(&host, "toggle_sidebar", Value::Null);
    assert_eq!(stage, &children(&host).unwrap()[0]);
}
