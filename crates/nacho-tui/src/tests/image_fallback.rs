use super::{TuiState, UiNode, UiSnapshot, json, render_to_string};
use serde_json::Value;

fn snapshot() -> Value {
    json!({
        "root": {"type":"column","children":[
            {"type":"text","value":"Above"},
            {"type":"box","style":{
                "key":"layer",
                "image_patch_atlas":{
                    "source_width":2, "source_height":1,
                    "atlas_width":1, "atlas_height":1, "rgba_base64":"/wAA/w==",
                    "frames":[{"atlas_x":0,"atlas_y":0,"x":1,"y":0,"width":1,"height":1}],
                    "timeline":[{"frame":null,"hold_ms":200},{"frame":0,"hold_ms":100}]
                }
            },"children":[{"type":"image","id":"still","alt":"Swatch",
                "source":{"kind":"asset","name":"sample"},"height":220,"fit":"cover"}]},
            {"type":"text","value":"Below"}
        ]}
    })
}

fn assert_still(width: u16, height: u16) {
    let mut wire = snapshot();
    let hinted: UiSnapshot = serde_json::from_value(wire.clone()).unwrap();
    let Some(UiNode::Column { children, .. }) = &hinted.root else {
        unreachable!()
    };
    assert!(matches!(&children[1], UiNode::Box { style, .. } if style.image_patch_atlas.is_some()));
    let layer = &mut wire["root"]["children"][1];
    layer["style"]["image_patch_atlas"]["atlas_width"] = json!(0);
    let malformed: UiSnapshot = serde_json::from_value(wire.clone()).unwrap();
    let layer = &mut wire["root"]["children"][1];
    *layer = layer["children"][0].take();
    let plain: UiSnapshot = serde_json::from_value(wire).unwrap();
    let mut state = TuiState::default();
    let expected = render_to_string(&plain, &mut state, width, height);
    let rows: Vec<_> = expected
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(rows, ["Above", "[img: Swatch]", "Below"]);
    assert_eq!(expected.lines().nth(2).map(str::trim), Some("Below"));
    for snapshot in [&hinted, &malformed, &hinted] {
        for tick in [0, 1, 2, 1000] {
            state.spinner_frame = tick;
            assert_eq!(
                render_to_string(snapshot, &mut state, width, height),
                expected
            );
            assert_eq!(state.spinner_frame, tick);
            assert!(state.hit_regions.is_empty());
        }
    }
    if std::env::var_os("NACHO_TUI_DUMP").is_some() {
        eprintln!("=== {width}x{height} ===\n{expected}");
    }
}

#[test]
fn single_still_at_80x24() {
    assert_still(80, 24);
}

#[test]
fn single_still_at_132x40() {
    assert_still(132, 40);
}
