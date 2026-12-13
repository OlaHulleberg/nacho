use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{Rgba, RgbaImage};
use nacho_contracts::ui::{ImagePatchFrame, ImagePatchHold};
use std::time::Duration;

fn hold(frame: Option<u8>, hold_ms: u16) -> ImagePatchHold {
    ImagePatchHold { frame, hold_ms }
}

fn example() -> ImagePatchAtlas {
    ImagePatchAtlas {
        source_width: 4,
        source_height: 2,
        atlas_width: 2,
        atlas_height: 1,
        rgba_base64: STANDARD.encode([255, 0, 0, 255, 255, 0, 0, 0]),
        frames: vec![ImagePatchFrame {
            atlas_x: 0,
            atlas_y: 0,
            x: 1,
            y: 0,
            width: 2,
            height: 1,
        }],
        timeline: vec![
            hold(None, 2400),
            hold(Some(0), 120),
            hold(Some(0), 180),
            hold(None, 800),
        ],
    }
}

fn png() -> Vec<u8> {
    let mut encoded = std::io::Cursor::new(Vec::new());
    let image = RgbaImage::from_pixel(4, 2, Rgba([50, 100, 150, 255]));
    image
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
    encoded.into_inner()
}

#[test]
fn one_grid_for_cover_and_patch_with_fractional_zoom() {
    let spec = example();
    let layers = Layers::decode(&png(), &spec).unwrap();
    for unit in [4, 5, 8] {
        let target = (unit * 2, unit * 2);
        let still = layers.render(None, ImageFit::Cover, target);
        let patch = layers.render(spec.frames.first(), ImageFit::Cover, target);
        for (x, y, pixel) in patch.enumerate_pixels() {
            if x < unit && y < unit {
                assert_eq!(*pixel, Rgba([0, 0, 255, 255]));
            } else {
                assert_eq!(pixel, still.get_pixel(x, y));
            }
        }
        assert_eq!(still, layers.render(None, ImageFit::Cover, target));
    }
}

#[test]
fn straight_alpha_blends_over_original_and_never_the_previous_pose() {
    let mut spec = example();
    spec.rgba_base64 = STANDARD.encode([250, 0, 50, 128, 0, 0, 0, 0]);
    let layers = Layers::decode(&png(), &spec).unwrap();
    let frame = layers.render(spec.frames.first(), ImageFit::Fill, (4, 2));
    let pixel = frame.get_pixel(1, 0);
    assert!((99..=101).contains(&pixel[0]));
    assert!((149..=151).contains(&pixel[2]));
    assert_eq!(*frame.get_pixel(2, 0), Rgba([150, 100, 50, 255]));
}

#[test]
fn shared_decode_expires_on_last_unmount() {
    let cache = Activity::default();
    let first = cache.layers(42, &png(), &example()).unwrap();
    let second = cache.layers(42, &[], &example()).unwrap();
    assert!(Rc::ptr_eq(&first, &second));
    drop((first, second));
    assert!(cache.layers(42, &[], &example()).is_none());
}

#[test]
fn mismatch_corruption_and_extreme_metadata_fall_back() {
    let bytes = png();
    let invalid = |spec: ImagePatchAtlas| assert!(Layers::decode(&bytes, &spec).is_none());
    invalid(ImagePatchAtlas {
        source_width: 8,
        ..example()
    });
    invalid(ImagePatchAtlas {
        atlas_width: 0,
        ..example()
    });
    invalid(ImagePatchAtlas {
        rgba_base64: "bad".into(),
        ..example()
    });
    invalid(ImagePatchAtlas {
        source_width: u16::MAX,
        source_height: u16::MAX,
        ..example()
    });
    let mut overflow = example();
    overflow.frames[0].atlas_x = u16::MAX;
    invalid(overflow);
    assert!(Layers::decode(&[], &example()).is_none());
}

#[test]
fn only_schedule_changed_holds_including_across_wrap() {
    let timeline = Timeline::new(&example()).unwrap();
    let mut clock = Clock::default();
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    for ms in [0, 120, 2399] {
        assert_eq!(
            clock.sample(&timeline, at(ms), true),
            (None, Some(at(2400)))
        );
    }
    for ms in [2400, 2520, 2699] {
        assert_eq!(
            clock.sample(&timeline, at(ms), true),
            (Some(0), Some(at(2700)))
        );
    }
    assert_eq!(
        clock.sample(&timeline, at(2700), true),
        (None, Some(at(5900)))
    );
    assert_eq!(
        clock.sample(&timeline, at(3500), true),
        (None, Some(at(5900)))
    );
}

#[test]
fn suspension_restarts_lead_in_and_static_timelines_never_wake() {
    let timeline = Timeline::new(&example()).unwrap();
    let mut clock = Clock::default();
    let now = Instant::now();
    let at = |ms| now + Duration::from_millis(ms);
    clock.sample(&timeline, now, true);
    assert_eq!(clock.sample(&timeline, at(2450), true).0, Some(0));
    assert_eq!(clock.sample(&timeline, at(2451), false), (None, None));
    assert_eq!(
        clock.sample(&timeline, at(2500), true),
        (None, Some(at(4900)))
    );
    let timeline = Timeline::new(&ImagePatchAtlas {
        timeline: vec![hold(None, 30000)],
        ..example()
    })
    .unwrap();
    assert_eq!(clock.sample(&timeline, at(2600), true), (None, None));
}

#[test]
fn no_immediate_first_pose_or_short_or_invalid_holds() {
    for timeline in [
        vec![],
        vec![hold(Some(0), 100)],
        vec![hold(None, 99)],
        vec![hold(None, 30001)],
        vec![hold(None, 100), hold(Some(1), 100)],
    ] {
        assert!(
            Timeline::new(&ImagePatchAtlas {
                timeline,
                ..example()
            })
            .is_none()
        );
    }
}
