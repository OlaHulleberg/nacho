use nacho_contracts::ui::{ImagePatchAtlas, ImagePatchFrame, ImagePatchHold};

const WIDTH: u16 = 391;
const HEIGHT: u16 = 110;
pub(super) const DISPLAY_WIDTH: u16 = WIDTH * 2;
pub(super) const DISPLAY_HEIGHT: u16 = HEIGHT * 2;

pub(super) fn welcome(night: bool) -> Box<ImagePatchAtlas> {
    let (lake_x, lake_y, pixels) = if night {
        (259, 82, include_str!("../../art/welcome-night.rgba.b64"))
    } else {
        (251, 80, include_str!("../../art/welcome-day.rgba.b64"))
    };
    let mut frames = vec![
        patch(0, lake_x, lake_y, 12, 3),
        patch(3, lake_x, lake_y, 12, 3),
        patch(6, lake_x, lake_y, 12, 3),
        patch(9, 354, 71, 8, 11),
        patch(20, 354, 71, 8, 11),
        patch(31, 336, 51, 4, 4),
    ];
    if night {
        frames.extend([patch(35, 337, 17, 3, 3), patch(38, 337, 17, 3, 3)]);
    }
    Box::new(ImagePatchAtlas {
        source_width: WIDTH,
        source_height: HEIGHT,
        atlas_width: 12,
        atlas_height: if night { 41 } else { 35 },
        rgba_base64: pixels.to_owned(),
        frames,
        timeline: timeline(night),
    })
}

fn patch(atlas_y: u16, x: u16, y: u16, width: u16, height: u16) -> ImagePatchFrame {
    ImagePatchFrame {
        atlas_x: 0,
        atlas_y,
        x,
        y,
        width,
        height,
    }
}

fn still(hold_ms: u16) -> ImagePatchHold {
    ImagePatchHold {
        frame: None,
        hold_ms,
    }
}

fn pose(frame: u8, hold_ms: u16) -> ImagePatchHold {
    ImagePatchHold {
        frame: Some(frame),
        hold_ms,
    }
}

fn timeline(night: bool) -> Vec<ImagePatchHold> {
    let mut holds = Vec::new();
    let tail = [pose(3, 180), pose(4, 120), pose(3, 180)];
    let ear = [pose(5, 160)];
    for beat in [tail.as_slice(), ear.as_slice()] {
        holds.extend([
            still(2400),
            pose(0, 160),
            pose(1, 160),
            pose(2, 160),
            still(3920),
        ]);
        holds.extend_from_slice(beat);
        let end = 6800 + beat.iter().map(|hold| hold.hold_ms).sum::<u16>();
        if night {
            holds.extend([still(10000 - end), pose(6, 140), pose(7, 140), still(3720)]);
        } else {
            holds.push(still(14000 - end));
        }
    }
    holds
}
