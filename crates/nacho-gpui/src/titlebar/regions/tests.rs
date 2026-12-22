use gpui::{WindowButton::*, WindowControls, div};

use super::*;
use crate::titlebar::{BUTTON_WIDTH, EMPTY, TRAFFIC_LIGHT_INSET};

fn pane(width: Option<u16>, marker: bool) -> UiNode {
    let header = UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            window_region: WindowRegion::Drag,
            height: Some(46),
            ..Default::default()
        },
        children: vec![UiNode::Row {
            gap: 8,
            children: if marker {
                vec![UiNode::WindowControls]
            } else {
                vec![UiNode::Spacer]
            },
        }],
    };
    UiNode::Box {
        style: NodeStyle {
            width,
            full_height: true,
            ..Default::default()
        },
        children: vec![header],
    }
}

#[test]
fn right_controls_reserve_space_in_the_last_pane_not_the_marker_pane() {
    let root = UiNode::Row {
        gap: 0,
        children: vec![pane(Some(252), true), pane(None, false)],
    };
    let layout = WindowButtonLayout {
        right: [Some(Minimize), Some(Maximize), Some(Close)],
        ..EMPTY
    };
    let bar = Titlebar::custom(&root, layout, WindowControls::default());
    assert!(!bar.inline());
    assert_eq!(bar.regions[0].right, 0);
    assert_eq!(bar.regions[1].right, 3 * BUTTON_WIDTH);
}

#[test]
fn compact_pane_moves_below_native_lights_and_shares_the_inset() -> Result<(), &'static str> {
    let root = UiNode::Row {
        gap: 0,
        children: vec![pane(Some(48), false), pane(None, true)],
    };
    let bar = Titlebar::arrange(&root, EMPTY, TRAFFIC_LIGHT_INSET, 0);
    assert_eq!(bar.layout, EMPTY);
    let mut compact = bar.inset(div().h_full(), bar.regions[0].pane.ok_or("missing pane")?);
    assert_eq!(compact.style().margin.top, Some(px(46.).into()));
    let mut header = bar.inset(div(), bar.regions[0].style);
    assert_eq!(header.style().margin.top, None);
    assert_eq!(bar.regions[1].left, TRAFFIC_LIGHT_INSET - 48);
    Ok(())
}

#[test]
fn left_controls_clear_only_the_compact_pane() -> Result<(), &'static str> {
    let layout = WindowButtonLayout {
        left: [Some(Close), Some(Minimize), Some(Maximize)],
        ..EMPTY
    };
    for width in [48, 252] {
        let root = UiNode::Row {
            gap: 0,
            children: vec![pane(Some(width), false), pane(None, true)],
        };
        let bar = Titlebar::custom(&root, layout, WindowControls::default());
        let panel = bar.regions[0].pane.ok_or("missing pane")?;
        let mut panel = bar.inset(div().h_full(), panel);
        let mut header = bar.inset(div(), bar.regions[0].style);
        assert_eq!(header.style().margin.top, None);
        assert_eq!(panel.style().margin.top.is_some(), width == 48);
        assert_eq!(
            bar.regions[1].left,
            (3 * BUTTON_WIDTH).saturating_sub(width)
        );
    }
    Ok(())
}

#[test]
fn single_pane_reserves_both_edges_but_not_unsupported_buttons() {
    let root = pane(None, true);
    let layout = WindowButtonLayout {
        left: [Some(Close), None, None],
        right: [Some(Maximize), Some(Minimize), None],
    };
    let supported = WindowControls {
        minimize: false,
        ..Default::default()
    };
    let bar = Titlebar::custom(&root, layout, supported);
    assert_eq!(bar.layout.right, [Some(Maximize), None, None]);
    assert_eq!(bar.regions[0].left, BUTTON_WIDTH);
    assert_eq!(bar.regions[0].right, BUTTON_WIDTH);
}

#[test]
fn no_marker_does_not_add_controls_to_drag_regions() {
    let root = pane(None, false);
    let layout = WindowButtonLayout {
        left: [Some(Close), None, None],
        ..EMPTY
    };
    let bar = Titlebar::custom(&root, layout, WindowControls::default());
    assert!(bar.regions.is_empty());
    assert!(bar.inline());
}
