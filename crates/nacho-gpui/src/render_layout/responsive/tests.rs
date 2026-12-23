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
                .find(|q| q.background.as_solid() == Some(rgb(color).into()))
                .map_or(0., |q| q.bounds.size.width.as_f32() / window.scale_factor())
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
    let back =
        |cx: &mut VisualTestContext| cx.update(|_, cx| app.update(cx, NachoApp::navigate_back));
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
