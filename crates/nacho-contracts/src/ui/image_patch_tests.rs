#![allow(clippy::unwrap_used)]

use super::NodeStyle;
use crate::ui::UiNode;
use serde::{Deserialize, Serialize};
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
fn absent_and_legacy_styles_keep_the_still() {
    #[derive(Deserialize, Serialize)]
    struct LegacyStyle {
        key: String,
    }

    let mut wire = round_trip(wrapper(sample()));
    assert_eq!(wire["style"]["image_patch_atlas"], sample());
    let old: LegacyStyle = serde_json::from_value(wire["style"].take()).unwrap();
    wire["style"] = serde_json::to_value(old).unwrap();
    let still = round_trip(wire);
    assert_eq!(still, round_trip(wrapper(Value::Null)));
    assert!(still["style"].get("image_patch_atlas").is_none());
    assert_eq!(still["children"][0]["alt"], "Square");
    let mut future = wrapper(sample());
    future["style"]["future_field"] = json!(true);
    assert_eq!(round_trip(future), round_trip(wrapper(sample())));
}

#[test]
fn invalid_hint_never_loses_the_wrapper_or_its_child() {
    let still = round_trip(wrapper(Value::Null));
    for (path, value) in [
        ("/source_width", json!(0)),
        ("/source_height", json!("3")),
        ("/atlas_height", json!(-1)),
        ("/atlas_width", json!(65536)),
        ("/frames/0/width", json!(0)),
        ("/frames/0/height", json!(2)),
        ("/frames/0/atlas_x", json!(65535)),
        ("/frames/0/atlas_y", json!(1)),
        ("/frames/0/x", json!(4)),
        ("/frames/0/y", json!(65535)),
        ("/frames", json!([])),
        ("/frames", json!(vec![sample()["frames"][0].clone(); 17])),
        ("/timeline", json!([])),
        ("/timeline/0/hold_ms", json!(29901)),
        ("/timeline/1/hold_ms", json!(99)),
        ("/timeline/1/frame", json!(1)),
        ("/rgba_base64", json!("AAAA")),
        ("/rgba_base64", json!("!!AA/w==")),
        ("/rgba_base64", json!("/wAA/x==")),
        ("/rgba_base64", json!("/wAA/wAA")),
    ] {
        let mut hint = sample();
        *hint.pointer_mut(path).unwrap() = value;
        assert_eq!(round_trip(wrapper(hint)), still, "{path}");
    }
    let mut future = sample();
    future["future_format"] = json!(true);
    assert_eq!(round_trip(wrapper(future)), still);
    assert_eq!(round_trip(wrapper(json!(42))), still);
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
