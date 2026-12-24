use std::sync::Arc;

use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, point, px, rgb, size};
use gpui_component::Root;
use nacho_contracts::ui::{
    UiActionReq, UiActionRes, UiClientContext, UiNode, UiSnapshot, UiUpdateRes, UiViewport,
};
use serde_json::json;

use super::{PaneState, Viewport};
use crate::{NachoApp, UiBackend, UiFuture};

fn layout(selection: &str) -> UiNode {
    serde_json::from_value(json!({
        "type": "box",
        "style": {"axis":"horizontal","full_height":true},
        "children": [
            {"type":"box", "style":{
                "key":"a","width":240,"full_height":true,"colors":{"bg":"#ff0000"},
                "compact_pane":{"label":"A","icon":"list"}
            }},
            {"type":"box", "style":{
                "key":"b","axis":"horizontal","flex_grow":1,"full_height":true,
                "compact_pane":{"label":"B","icon":"list","primary_selection":selection}
            }, "children":[
                {"type":"box","style":{
                    "flex_grow":1,"full_height":true,"colors":{"bg":"#00ff00"}
                }},
                {"type":"box","style":{
                    "key":"c","width":320,"full_height":true,"colors":{"bg":"#0000ff"},
                    "compact_pane":{"label":"C","icon":"list"}
                }}
            ]}
        ]
    }))
    .unwrap()
}

#[test]
fn breakpoints_follow_logical_dimensions() {
    let mut viewport = Viewport {
        width: 960.,
        height: 720.,
        ..Default::default()
    };
    assert_eq!(viewport.breakpoint(), UiViewport::Wide);
    assert_eq!(viewport.columns(4), 4);
    assert!(!viewport.single_pane());
    viewport.width = 600.;
    assert_eq!(viewport.breakpoint(), UiViewport::Medium);
    assert_eq!(viewport.columns(4), 2);
    assert!(viewport.single_pane());
    viewport.width = 360.;
    assert_eq!(viewport.breakpoint(), UiViewport::Compact);
    assert_eq!(viewport.columns(4), 1);
    assert_eq!(viewport.popup_width(), 340.);
    assert!(viewport.stack_menu());
    let intro = serde_json::from_value(json!({
        "type":"box", "style":{"min_viewport_height":520}
    }))
    .unwrap();
    assert!(viewport.fits(&intro));
    viewport.height = 320.;
    assert!(!viewport.fits(&intro));
}

#[test]
fn insets_constrain_layout_and_popup_anchor_with_keyboard_open() {
    let viewport = Viewport::inset(
        size(px(620.), px(720.)),
        gpui::Edges {
            left: px(12.),
            right: px(12.),
            top: px(24.),
            bottom: px(276.),
        },
    );
    assert_eq!(viewport.width, 596.);
    assert_eq!(viewport.height, 420.);
    assert!(viewport.tight() && viewport.short());
    assert_eq!(viewport.popup_margin().bottom, px(286.));
    assert_eq!(viewport.popup_origin(), Some(point(px(310.), px(34.))));
    assert_eq!(viewport.popup_width(), 576.);
}

#[test]
fn navigation_keeps_overlays_and_returns_to_changed_primary_selection() {
    let viewport = Viewport {
        width: 360.,
        height: 720.,
        ..Default::default()
    };
    let mut state = PaneState::default();
    let root = layout("one");
    assert_eq!(state.prepare(&root, viewport).len(), 3);
    assert_eq!(state.selected(), Some("b"));
    state.active = Some("a".into());
    let UiNode::Box { children, .. } = &root else {
        unreachable!()
    };
    let filter = state.visibility(children, viewport);
    assert!(filter.shows(&children[0]));
    assert!(!filter.shows(&children[1]));
    assert!(filter.shows(&UiNode::Overlay {
        id: "layer".into(),
        dim_backdrop: true,
        dismiss: None,
        children: vec![]
    }));
    state.prepare(&layout("two"), viewport);
    assert_eq!(state.selected(), Some("b"));
    state.prepare(&UiNode::Spacer, viewport);
    assert_eq!(state.selected(), None);
}

struct Fixture(UiNode);

impl UiBackend for Fixture {
    fn get_ui_snapshot(&self, _: UiClientContext) -> UiFuture<'_, UiSnapshot> {
        Box::pin(async {
            Ok(UiSnapshot {
                root: Some(self.0.clone()),
                ..Default::default()
            })
        })
    }

    fn get_ui_update(&self, _: Option<u64>, _: UiClientContext) -> UiFuture<'_, UiUpdateRes> {
        Box::pin(async { Ok(UiUpdateRes::Unchanged { version: 0 }) })
    }

    fn dispatch_ui_action(&self, _: UiActionReq, _: UiClientContext) -> UiFuture<'_, UiActionRes> {
        panic!("pane navigation should not dispatch a plugin action")
    }
}

fn widths(cx: &mut VisualTestContext) -> [f32; 3] {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        [0xff0000, 0x00ff00, 0x0000ff].map(|color| {
            quads
                .iter()
                .filter(|q| q.background.as_solid() == Some(rgb(color).into()))
                .map(|q| q.bounds.size.width.as_f32() / window.scale_factor())
                .fold(0., f32::max)
        })
    })
}

fn mount(cx: &mut TestAppContext, root: UiNode) -> (Entity<NachoApp>, &mut VisualTestContext) {
    cx.background_executor.allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        cx.set_reduce_motion(true);
    });
    let runtime = Arc::new(tokio::runtime::Runtime::new().unwrap());
    let mut handle = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| {
            let backend = Arc::new(Fixture(root.clone()));
            let mut app = NachoApp::with_backend(runtime, backend, window, cx);
            app.ui_root = Some(Arc::new(root));
            app
        });
        handle = Some(view.clone());
        Root::new(view, window, cx)
    });
    cx.simulate_resize(size(px(360.), px(720.)));
    (handle.unwrap(), cx)
}

#[gpui::test]
fn taps_and_resizes_reflow_nested_panes_without_mutating_widths(cx: &mut TestAppContext) {
    let (_, cx) = mount(cx, layout("one"));
    assert_eq!(widths(cx), [0., 360., 0.]);
    cx.simulate_click(point(px(60.), px(692.)), Default::default());
    assert_eq!(widths(cx), [360., 0., 0.]);
    cx.simulate_click(point(px(300.), px(692.)), Default::default());
    assert_eq!(widths(cx), [0., 0., 360.]);
    cx.simulate_resize(size(px(1200.), px(720.)));
    assert_eq!(widths(cx), [240., 640., 320.]);
    cx.simulate_resize(size(px(320.), px(680.)));
    assert_eq!(widths(cx), [0., 0., 320.]);
    cx.simulate_click(point(px(160.), px(650.)), Default::default());
    assert_eq!(widths(cx), [0., 320., 0.]);
}

#[gpui::test]
fn back_only_consumes_secondary_pane_navigation(cx: &mut TestAppContext) {
    let (app, cx) = mount(cx, layout("one"));
    let back = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| app.update(cx, |app, cx| app.navigate_back(false, window, cx)))
    };
    assert_eq!(widths(cx), [0., 360., 0.]);
    assert!(!back(cx));
    cx.simulate_click(point(px(300.), px(692.)), Default::default());
    assert_eq!(widths(cx), [0., 0., 360.]);
    cx.simulate_resize(size(px(1200.), px(720.)));
    assert_eq!(widths(cx), [240., 640., 320.]);
    assert!(!back(cx));
    cx.simulate_resize(size(px(360.), px(720.)));
    assert_eq!(widths(cx), [0., 0., 360.]);
    assert!(back(cx));
    assert_eq!(widths(cx), [0., 360., 0.]);
    assert!(cx.update(|window, cx| app.read(cx).focus_handle.is_focused(window)));
    assert!(!back(cx));
}

#[gpui::test]
fn embedded_insets_hide_optional_content_and_bound_plugin_overlays(cx: &mut TestAppContext) {
    let root = serde_json::from_value(json!({
        "type": "box", "style": {"full_height":true},
        "children": [
            {"type":"box", "style":{
                "height":180,"min_viewport_height":520,"colors":{"bg":"#ff0000"}
            }},
            {"type":"overlay","id":"dialog","children":[
                {"type":"box","style":{
                    "width":510,"height":100,"colors":{"bg":"#0000ff"}
                }}
            ]}
        ]
    }))
    .unwrap();
    let (app, cx) = mount(cx, root);
    assert_eq!(widths(cx), [360., 0., 340.]);
    let insets = gpui::Edges {
        bottom: px(300.),
        ..Default::default()
    };
    cx.update(|_, cx| app.update(cx, |app, cx| app.set_viewport_insets(insets, cx)));
    assert_eq!(widths(cx), [0., 0., 340.]);
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.set_viewport_insets(Default::default(), cx)
        })
    });
    assert_eq!(widths(cx), [360., 0., 340.]);
}

#[gpui::test]
fn compact_backdrop_fade_only_covers_the_visible_crop(cx: &mut TestAppContext) {
    let root = serde_json::from_value(json!({
        "type": "box", "style": {"position":{"kind":"relative"},"height":200,"overflow":"hidden"},
        "children": [
            {"type":"box", "style":{
                "width":780,"position":{"kind":"absolute","top":0,"right":0,"bottom":0},
                "compact_fade_left":76
            }}
        ]
    }))
    .unwrap();
    let (_, cx) = mount(cx, root);
    let gradient_width = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window
                .painted_quads()
                .iter()
                .find(|q| q.background.as_solid().is_none())
                .map(|q| q.bounds.size.width.as_f32() / window.scale_factor())
        })
    };
    assert_eq!(gradient_width(cx), Some(360.));
    cx.simulate_resize(size(px(1200.), px(720.)));
    assert_eq!(gradient_width(cx), None);
}

#[test]
fn media_cascades_per_field_with_inclusive_logical_bounds() {
    let style: nacho_contracts::ui::NodeStyle = serde_json::from_value(json!({
        "width": 96, "media": [
            {"max_width":360, "min_height":420, "hidden":true,"width":64,"padding_y":2},
            {"min_width":360, "max_height":420,"hidden":false,"width":48,"max_width_px":40},
            {"min_width":361, "max_height":420,"width":24}
        ]
    }))
    .unwrap();
    let viewport = Viewport {
        width: 360.,
        height: 420.,
        ..Default::default()
    };
    let resolved = viewport.resolve(&style);
    assert_eq!(resolved.width, Some(48));
    assert_eq!(resolved.max_width, Some(40));
    assert_eq!(resolved.padding_y, Some(2));
    assert_eq!(style.width, Some(96));
    let node = UiNode::Box {
        style,
        children: vec![],
    };
    assert!(viewport.fits(&node));
    assert!(
        !Viewport {
            height: 421.,
            ..viewport
        }
        .fits(&node)
    );
    let empty = nacho_contracts::ui::NodeStyle::default();
    assert!(serde_json::to_value(empty).unwrap().get("media").is_none());
}

#[gpui::test]
fn inset_media_changes_axis_and_removes_hidden_gap_on_repaint(cx: &mut TestAppContext) {
    let root = serde_json::from_value(json!({
        "type":"box","style":{"full_height":true,"media":[
            {"max_width":340,"max_height":420,"axis":"horizontal","gap":6,"padding_x":8}
        ]},
        "children":[
            {"type":"box","style":{"flex_grow":1,"colors":{"bg":"#ff0000"}}},
            {"type":"box","style":{"flex_grow":1,"colors":{"bg":"#00ff00"},
                "media":[{"max_width":340,"max_height":420,"hidden":true}]}},
            {"type":"box","style":{"flex_grow":1,"colors":{"bg":"#0000ff"}}}
        ]
    }))
    .unwrap();
    let (app, cx) = mount(cx, root);
    assert_eq!(widths(cx), [360.; 3]);
    let insets = gpui::Edges {
        left: px(10.),
        right: px(10.),
        bottom: px(300.),
        ..Default::default()
    };
    cx.update(|_, cx| app.update(cx, |app, cx| app.set_viewport_insets(insets, cx)));
    assert_eq!(widths(cx), [169., 0., 169.]);
    cx.update(|_, cx| {
        app.update(cx, |app, cx| {
            app.set_viewport_insets(Default::default(), cx)
        })
    });
    assert_eq!(widths(cx), [360.; 3]);
}

#[gpui::test]
fn landscape_rail_keeps_tabs_tappable_and_wide_panes_query_remaining_space(
    cx: &mut TestAppContext,
) {
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    tree["children"][1]["children"][0]["style"]["media"] =
        json!([{"max_width":600,"max_width_px":400}]);
    let (_, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    cx.simulate_resize(size(px(720.), px(360.)));
    assert_eq!(widths(cx), [0., 632., 0.]);
    cx.simulate_click(point(px(40.), px(25.)), Default::default());
    assert_eq!(widths(cx), [632., 0., 0.]);
    cx.simulate_resize(size(px(1160.), px(720.)));
    assert_eq!(widths(cx), [240., 400., 320.]);
    cx.simulate_resize(size(px(1200.), px(720.)));
    assert_eq!(widths(cx), [240., 640., 320.]);
}

#[gpui::test]
fn dock_indicator_tracks_selected_slot_and_inherits_the_pane_surface(cx: &mut TestAppContext) {
    let (_, cx) = mount(cx, layout("one"));
    let indicator = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let scale = window.scale_factor();
            window
                .painted_quads()
                .iter()
                .find(|q| q.background.as_solid().is_none())
                .map(|q| {
                    (
                        q.bounds.origin.x.as_f32() / scale,
                        q.bounds.size.width.as_f32() / scale,
                        q.bounds.size.height.as_f32() / scale,
                    )
                })
                .unwrap()
        })
    };
    for (x, index) in [(72., 0.), (285., 2.), (180., 1.)] {
        cx.simulate_click(point(px(x), px(674.)), Default::default());
        let (left, width, height) = indicator(cx);
        assert!((left - (22.5 + 105. * index)).abs() < 1.);
        assert_eq!((width, height), (105., 54.));
    }
    cx.simulate_click(point(px(71.), px(674.)), Default::default());
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let red = window
            .painted_quads()
            .iter()
            .filter(|q| q.background.as_solid() == Some(rgb(0xff0000).into()))
            .map(|q| q.bounds.size.height.as_f32() / window.scale_factor())
            .sum::<f32>();
        assert_eq!(red, 720.);
    });
    cx.simulate_resize(size(px(320.), px(366.)));
    let (_, width, height) = indicator(cx);
    assert!((96.0..=97.0).contains(&width));
    assert_eq!(height, 48.);
}

#[gpui::test]
fn four_destinations_keep_keyboard_and_pointer_targets_at_320(cx: &mut TestAppContext) {
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    tree["children"].as_array_mut().unwrap().push(json!({
        "type":"box", "style":{
            "key":"extra","full_height":true,
            "compact_pane":{"label":"More","icon":"list"}
        }, "children":[{"type":"divider"}]
    }));
    let (app, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    cx.simulate_resize(size(px(320.), px(640.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let selected = |cx: &mut VisualTestContext, expected: &str| {
        cx.update(|_, cx| assert_eq!(app.read(cx).pane_state.selected(), Some(expected)));
    };
    selected(cx, "b");
    for (key, destination) in [("enter", "a"), ("space", "b")] {
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let keystroke =
            cx.update(|_, cx| gpui::Keystroke::parse_with_os(key, cx.platform_info().os).unwrap());
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        selected(cx, destination);
    }
    for (x, key) in [(270., "extra"), (194., "c"), (55., "a"), (125., "b")] {
        cx.simulate_click(point(px(x), px(598.)), Default::default());
        selected(cx, key);
    }
}
