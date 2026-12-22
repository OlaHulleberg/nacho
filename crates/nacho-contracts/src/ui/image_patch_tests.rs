#![allow(clippy::unwrap_used)]

use super::NodeStyle;
use crate::ui::UiNode;
use serde_json::{Value, json};

fn sample() -> Value {
    json!({
        "source_width": 4, "source_height": 3,
        "atlas_width": 1, "atlas_height": 1, "rgba_base64": "/wAA/w==",
        "frames": [{"atlas_x":0, "atlas_y":0, "x":3, "y":2, "width":1, "height":1}],
        "timeline": [{"frame":null, "hold_ms":29900}, {"frame":0, "hold_ms":100}]
    })
}

fn wrapper(atlas: Value) -> Value {
    json!({
        "type":"box", "style":{"key":"layer", "image_patch_atlas":atlas},
        "children":[{"type":"image", "id":"still", "alt":"Square",
            "source":{"kind":"asset","name":"background"}}]
    })
}

fn round_trip(value: Value) -> Value {
    serde_json::to_value(serde_json::from_value::<UiNode>(value).unwrap()).unwrap()
}

#[test]
fn exact_frame_and_byte_limits_apply_in_both_directions() {
    let mut hint = sample();
    hint["frames"] = json!(vec![hint["frames"][0].clone(); 16]);
    hint["timeline"][1]["frame"] = json!(15);
    hint["atlas_width"] = json!(256);
    hint["atlas_height"] = json!(192);
    hint["rgba_base64"] = json!("A".repeat(256 * 1024));
    hint["source_width"] = json!(1024);
    hint["source_height"] = json!(976);
    let wire = round_trip(wrapper(hint.clone()));
    assert_eq!(wire["style"]["image_patch_atlas"], hint);
    let mut style: NodeStyle = serde_json::from_value(wire["style"].clone()).unwrap();
    style.image_patch_atlas.as_mut().unwrap().source_height += 1;
    assert!(
        serde_json::to_value(style)
            .unwrap()
            .get("image_patch_atlas")
            .is_none()
    );
    let still = round_trip(wrapper(Value::Null));
    hint["source_height"] = json!(977);
    assert_eq!(round_trip(wrapper(hint.clone())), still);
    hint["source_height"] = json!(3);
    hint["atlas_height"] = json!(195);
    hint["rgba_base64"] = json!("A".repeat(260 * 1024));
    assert_eq!(round_trip(wrapper(hint)), still);
}
