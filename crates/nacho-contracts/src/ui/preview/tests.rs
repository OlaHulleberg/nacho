use super::{UiActionReq, UiNode, UiPreview};
use serde_json::{Value, json};
use std::error::Error;

fn request(id: &str, action: &str) -> UiActionReq {
    UiActionReq {
        surface_id: id.into(),
        service: "control".into(),
        plugin_id: String::new(),
        action_id: action.into(),
        payload: Value::Null,
    }
}

fn capture(node: &UiNode, req: &UiActionReq) -> Result<UiPreview, Box<dyn Error>> {
    UiPreview::capture(node, req).ok_or_else(|| "preview missing".into())
}

#[test]
fn segment_updates_remain_within_one_group() -> Result<(), Box<dyn Error>> {
    let mut group = json!({"type":"box","style":{"key":"one","action_preview":{
        "kind":"segments","selected":"secondary","unselected":"ghost"
    }},"children":[
        {"type":"action_button","id":"a","service":"control","action_id":"pick"},
        {"type":"action_button","id":"b","service":"control","action_id":"custom","variant":"ghost"}
    ]});
    let original: UiNode = serde_json::from_value(group.clone())?;
    let preview = capture(&original, &request("b", "custom"))?;
    let next = serde_json::to_value(preview.project(&original))?;
    assert_eq!(next["children"][0]["variant"], "ghost");
    assert_eq!(next["children"][1]["variant"], "secondary");
    group["style"]["key"] = json!("two");
    assert!(preview.project(&serde_json::from_value(group)?).is_none());
    assert!(UiPreview::capture(&original, &request("b", "wrong")).is_none());
    Ok(())
}

#[test]
fn moves_require_the_same_siblings_and_do_not_replay_on_confirmation() -> Result<(), Box<dyn Error>>
{
    let row = |key| {
        json!({"type":"box","style":{"key":key},"children":[
            {"type":"action_button","id":key,"service":"control","action_id":"down"}
        ]})
    };
    let root: UiNode = serde_json::from_value(json!({
        "type":"box","style":{"key":"rows","action_preview":{"kind":"reorder",
        "later":{"service":"control","action_id":"down"}}},"children":[row("a"),row("b"),row("c")]
    }))?;
    let movement = capture(&root, &request("a", "down"))?;
    let shown = movement.project(&root).ok_or("not moved")?;
    assert_eq!(
        serde_json::to_value(&shown)?["children"][1]["style"]["key"],
        "a"
    );
    assert!(movement.project(&shown).is_none());
    assert!(UiPreview::capture(&root, &request("c", "down")).is_none());
    assert_eq!(
        serde_json::to_value(&root)?["children"][0]["style"]["key"],
        "a"
    );
    Ok(())
}

#[test]
fn side_panel_and_footer_can_change_without_relabeling_the_trigger() -> Result<(), Box<dyn Error>> {
    let root: UiNode = serde_json::from_value(
        json!({"type":"dropdown","id":"d","label":"Original","side_panel":{
            "title":"Options","items":[
                {"id":"a","label":"A","active":true,"service":"control","action_id":"pick"},
                {"id":"b","label":"B","service":"control","action_id":"pick"}
            ],"footer_picker":{"title":"Level","options":[
                {"id":"c","label":"C","icon":"c","service":"control","action_id":"level"}
            ]}
        }}),
    )?;
    let side = capture(&root, &request("b", "pick"))?;
    let footer = capture(&root, &request("c", "level"))?;
    assert!(!side.same_target(&footer));
    let updated = side.project(&root).ok_or("missing side")?;
    let view = serde_json::to_value(footer.project(&updated))?;
    assert_eq!(view["label"], "Original");
    assert_eq!(view["side_panel"]["items"][1]["active"], true);
    assert_eq!(
        view["side_panel"]["footer_picker"]["options"][0]["active"],
        true
    );
    Ok(())
}

#[test]
fn disclosure_targets_its_own_header_not_a_nested_action() -> Result<(), Box<dyn Error>> {
    let root: UiNode = serde_json::from_value(json!({
        "type":"box","style":{"key":"outer","action_preview":{"kind":"disclosure",
        "on":{"service":"control","action_id":"fold"},"expanded":true}},"children":[
            {"type":"clickable","id":"first","service":"control","action_id":"fold"},
            {"type":"clickable","id":"nested","service":"control","action_id":"fold"}
        ]
    }))?;
    assert!(UiPreview::capture(&root, &request("nested", "fold")).is_none());
    let pending = capture(&root, &request("first", "fold"))?;
    let next = serde_json::to_value(pending.project(&root))?;
    assert!(next["children"][1].is_null());
    assert_eq!(next["children"][0]["id"], "first");
    Ok(())
}

#[test]
fn unknown_action_preview_and_placement_preserve_forward_compatibility() -> Result<(), Box<dyn Error>>
{
    let raw = json!({
        "type": "box",
        "style": {
            "key": "rail",
            "compact_pane": {
                "label": "Threads",
                "icon": "layers",
                "placement": "floating_sheet"
            },
            "action_preview": {
                "kind": "swipe_archive",
                "threshold_px": 72
            }
        },
        "children": [
            {"type": "action_button", "id": "btn", "service": "control", "action_id": "act"}
        ]
    });
    let decoded: UiNode = serde_json::from_value(raw.clone())?;
    assert!(UiPreview::capture(&decoded, &request("btn", "act")).is_none());
    let roundtrip = serde_json::to_value(&decoded)?;
    assert_eq!(roundtrip["style"]["action_preview"], raw["style"]["action_preview"]);
    assert_eq!(roundtrip["style"]["compact_pane"]["placement"], "unknown");
    Ok(())
}
