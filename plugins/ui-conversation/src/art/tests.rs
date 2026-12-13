use super::{Scene, atlas, illustrated, welcome};
use crate::state::StudioState;
use nacho_contracts::ui::{ImagePatchAtlas, UiNode};
use serde_json::json;

#[test]
fn welcome_keeps_a_single_static_child_and_an_independent_title() -> serde_json::Result<()> {
    for (theme, night) in [("light", false), ("dark", true)] {
        let mut studio = StudioState {
            theme_mode: theme.into(),
            ..Default::default()
        };
        let mut wire = serde_json::to_value(welcome(&studio))?;
        let layer = &mut wire["children"][0];
        assert_eq!(
            layer["children"],
            json!([Scene::Welcome.image("welcome", night, 220)])
        );
        assert_eq!(layer["style"]["width"], 782);
        assert_eq!(layer["style"]["position"]["right"], 0);
        assert!(layer["style"]["position"].get("left").is_none());
        let spec = layer["style"]["image_patch_atlas"].take();
        assert_eq!(spec, json!(atlas::welcome(night)));
        studio.preferences.insert("focus".into(), json!(true));
        let focused = serde_json::to_value(welcome(&studio))?;
        assert!(
            focused["children"][0]["style"]
                .get("image_patch_atlas")
                .is_none()
        );
        assert_eq!(serde_json::from_value::<UiNode>(wire)?, welcome(&studio));
        studio.preferences.insert("artwork".into(), json!(false));
        assert!(matches!(welcome(&studio), UiNode::Row { .. }));
    }
    Ok(())
}

#[test]
fn banners_and_covers_never_opt_in_to_playback() -> serde_json::Result<()> {
    for index in 0..3 {
        for scene in [Scene::Banner(index), Scene::Cover(index)] {
            let image = scene.image("preview", true, 110);
            let preview = illustrated(110, 8, image, super::display("Preview", 20, false, None));
            assert!(!serde_json::to_string(&preview)?.contains("image_patch_atlas"));
        }
    }
    Ok(())
}

fn beats(spec: &ImagePatchAtlas) -> Vec<(u16, u8, u16)> {
    let mut time = 0;
    let mut moving = [0; 2];
    let mut beats = Vec::new();
    for hold in &spec.timeline {
        if let Some(index) = hold.frame {
            moving[usize::from(time / 14_000)] += hold.hold_ms;
            beats.push((time, index, hold.hold_ms));
        }
        time += hold.hold_ms;
    }
    assert_eq!(time, 28_000);
    assert!(moving.iter().all(|&duration| duration <= 2100));
    beats
}

#[test]
fn lake_then_alternating_cat_then_night_star() {
    for night in [false, true] {
        let mut expected = Vec::new();
        for start in [0, 14_000] {
            for i in 0..3 {
                expected.push((start + 2400 + 160 * u16::from(i), i, 160));
            }
            if start == 0 {
                expected.extend([(6800, 3, 180), (6980, 4, 120), (7100, 3, 180)]);
            } else {
                expected.push((20_800, 5, 160));
            }
            if night {
                expected.extend([(start + 10_000, 6, 140), (start + 10_140, 7, 140)]);
            }
        }
        let spec = atlas::welcome(night);
        assert_eq!(spec.frames.len(), if night { 8 } else { 6 });
        assert_eq!(beats(&spec), expected);
    }
}
