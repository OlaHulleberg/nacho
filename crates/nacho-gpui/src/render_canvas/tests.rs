use super::*;
use crate::theme::NachoPalette;

fn shapes(raw: serde_json::Value) -> Vec<CanvasShape> {
    serde_json::from_value(raw).unwrap()
}

fn spec<'a>(id: &'a str, shapes: &'a [CanvasShape]) -> CanvasSpec<'a> {
    CanvasSpec {
        id,
        width: 300.0,
        height: 120.0,
        background: Some("#101010"),
        shapes,
    }
}

#[test]
fn svg_draws_every_shape_kind_and_refuses_non_hex_colours() {
    let list = shapes(serde_json::json!([
        {"kind": "rect", "id": "room-a", "x": 10, "y": 10, "w": 80, "h": 40, "label": "Room <A>", "fill": "#2E7D32"},
        {"kind": "circle", "cx": 200, "cy": 60, "r": 20, "tone": "warning"},
        {"kind": "line", "x1": 0, "y1": 100, "x2": 100, "y2": 100, "arrow": true, "stroke": "url(javascript:x)"},
        {"kind": "text", "x": 5, "y": 115, "value": "Level 1"}
    ]));
    let svg = canvas_svg(&spec("floor", &list), NachoPalette::dark());
    assert!(svg.contains(r#"viewBox="0 0 300 120""#));
    assert!(svg.contains(r##"fill="#2E7D32" stroke="none""##));
    assert!(svg.contains("<circle") && svg.contains("<line") && svg.contains(">Level 1</text>"));
    assert!(svg.contains("Room &lt;A&gt;"));
    assert!(!svg.contains("javascript"));
    assert!(svg.contains(r#"marker-end="url(#a)""#) && svg.contains("context-stroke"));
    assert!(svg.contains(r##"fill="#101010""##));
}

#[test]
fn arrowless_drawings_carry_no_marker_defs() {
    let list = shapes(serde_json::json!([{"kind": "line", "x1": 0, "y1": 0, "x2": 9, "y2": 9}]));
    assert!(!canvas_svg(&spec("plain", &list), NachoPalette::dark()).contains("<defs>"));
}

#[test]
fn labels_are_escaped_and_inked_for_their_fill() {
    let list = shapes(serde_json::json!([
        {"kind": "rect", "id": "a", "x": 1, "y": 1, "w": 50, "h": 20, "label": "A & B", "fill": "#FFEB3B"}
    ]));
    let svg = canvas_svg(&spec("p", &list), NachoPalette::light());
    assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
    assert!(svg.contains(r##"fill="#000000">A &amp; B</text>"##));
}

#[test]
fn label_ink_follows_fill_luminance() {
    assert_eq!(ink_on("#FFEB3B"), "#000000");
    assert_eq!(ink_on("#1B5E20"), "#FFFFFF");
    assert_eq!(ink_on("#FFFFFF"), "#000000");
}

#[test]
fn hit_boxes_cover_the_shape_and_thin_lines_stay_clickable() {
    let list = shapes(serde_json::json!([
        {"kind": "rect", "id": "r", "x": 10, "y": 20, "w": 30, "h": 40},
        {"kind": "circle", "id": "c", "cx": 50, "cy": 50, "r": 5},
        {"kind": "line", "id": "l", "x1": 0, "y1": 10, "x2": 100, "y2": 10},
        {"kind": "rect", "id": "z", "x": 0, "y": 0, "w": 0, "h": 5}
    ]));
    assert_eq!(hit_box(&list[0]), Some((10.0, 20.0, 30.0, 40.0)));
    assert_eq!(hit_box(&list[1]), Some((45.0, 45.0, 10.0, 10.0)));
    assert_eq!(hit_box(&list[2]), Some((0.0, 6.0, 100.0, 8.0)));
    assert_eq!(hit_box(&list[3]), None);
}

#[test]
fn shape_click_merges_shape_id_into_the_target_payload() {
    let target = UiActionTarget {
        service: "service.demo".into(),
        plugin_id: "demo".into(),
        action_id: "pick".into(),
        payload: serde_json::json!({"floor": 1}),
    };
    let req = shape_request("floor", &target, "room-a");
    assert_eq!(req.surface_id, "floor");
    assert_eq!(req.action_id, "pick");
    assert_eq!(
        req.payload,
        serde_json::json!({"floor": 1, "shape_id": "room-a"})
    );
    let bare = UiActionTarget {
        payload: serde_json::Value::Null,
        ..target
    };
    assert_eq!(
        shape_request("f", &bare, "x").payload,
        serde_json::json!({"shape_id": "x"})
    );
}

#[test]
fn spec_clamps_sides_and_shape_count() {
    let node: UiNode = serde_json::from_value(serde_json::json!({
        "type": "canvas", "id": "big", "width": 60000, "height": 0, "shapes": []
    }))
    .unwrap();
    let (spec, target) = CanvasSpec::from_node(&node).unwrap();
    assert_eq!((spec.width, spec.height), (4096.0, 1.0));
    assert!(target.is_none());
}
