use super::{Scene, atlas, display, enabled, framed};
use crate::nodes;
use crate::state::StudioState;
use nacho_contracts::ui::{Align, NodeStyle, PositionSpec, UiNode};

pub(crate) fn welcome(studio: &StudioState) -> UiNode {
    let night = studio.theme_mode != "light";
    let accent = if night { "#FFB48B" } else { "#A24722" };
    let title = nodes::boxed(
        NodeStyle {
            position: Some(PositionSpec::Relative),
            align: Some(Align::Start),
            padding_x: Some(8),
            ..Default::default()
        },
        vec![
            display("What should we", 48, false, None),
            display("build?", 48, true, Some(accent)),
        ],
    );
    if !enabled(studio) {
        return nodes::row(18, vec![nodes::avatar(48), title]);
    }
    let backdrop = nodes::boxed(
        NodeStyle {
            position: Some(PositionSpec::Absolute {
                top: Some(0),
                right: Some(0),
                bottom: Some(0),
                left: None,
            }),
            width: Some(atlas::DISPLAY_WIDTH),
            compact_fade_left: Some(76),
            image_patch_atlas: (!studio.focused()).then(|| atlas::welcome(night)),
            ..Default::default()
        },
        vec![Scene::Welcome.image("welcome", night, atlas::DISPLAY_HEIGHT)],
    );
    framed(atlas::DISPLAY_HEIGHT, 0, backdrop, title)
}
