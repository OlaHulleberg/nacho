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
                "compact_pane":{"label":"A","icon":"list","placement":"drawer",
                    "dismiss_on":[{"service":"example","action_id":"pick"}]}
            }},
            {"type":"box", "style":{
                "key":"b","axis":"horizontal","flex_grow":1,"full_height":true,
                "compact_pane":{"label":"B","icon":"list","primary_selection":selection}
            }, "children":[
                {"type":"box","style":{
                    "flex_grow":1,"full_height":true,"colors":{"bg":"#00ff00"}
                },"children":[
                    {"type":"box","style":{"axis":"horizontal","height":44},"children":[
                        {"type":"action_button","id":"menu","variant":"icon","icon":"list",
                        "service":"client.pane","action_id":"open","payload":{"key":"a"}},
                        {"type":"spacer"},
                        {"type":"action_button","id":"next","variant":"icon","icon":"list",
                        "service":"client.pane","action_id":"open","payload":{"key":"c"}}
                    ]},
                    {"type":"composer","field_id":"input","action_id":"submit","attachment_scope":"one"}
                ]},
                {"type":"box","style":{
                    "key":"c","width":320,"full_height":true,"colors":{"bg":"#0000ff"},
                    "compact_pane":{"label":"C","icon":"list","placement":"page"}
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
    assert!(!filter.shows(&children[0]));
    assert!(filter.shows(&children[1]));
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

    fn dispatch_ui_action(
        &self,
        req: UiActionReq,
        _: UiClientContext,
    ) -> UiFuture<'_, UiActionRes> {
        assert!(matches!(
            req.surface_id.as_str(),
            "pane-back-b" | "pane-forward-b"
        ));
        Box::pin(std::future::pending())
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
fn drawer_carries_layout_transition_without_lag_or_drift(cx: &mut TestAppContext) {
    use std::time::{Duration, Instant};

    let mut tree = serde_json::to_value(layout("one")).unwrap();
    tree["children"][0]["children"] = json!([
        {"type":"box","style":{
            "key":"sidebar-archived-count","layout_transition":{"duration_ms":160},
            "position":{"kind":"absolute","left":272,"top":12},
            "width":24,"height":20,"colors":{"bg":"#ffff00"}
        }}
    ]);
    let (view, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    assert_eq!(widths(cx), [0., 360., 0.]);
    cx.update(|_, cx| cx.set_reduce_motion(false));
    cx.simulate_click(point(px(20.), px(20.)), Default::default());

    let [early, mid, open, settled] = [30, 60, 500, 660].map(|ms| {
        cx.update(|window, cx| {
            view.update(cx, |app, _| {
                app.pane_state
                    .drawer
                    .rewind(Instant::now() - Duration::from_millis(ms));
            });
            window.refresh();
            window.draw(cx).clear(cx);
            let quads = window.painted_quads();
            let quad = |color| {
                quads
                    .iter()
                    .find(|q| q.background.as_solid() == Some(rgb(color).into()))
                    .unwrap()
            };
            let panel = quad(0xff0000);
            let badge = quad(0xffff00);
            let x = panel.bounds.origin.x.as_f32();
            assert_eq!(
                badge.bounds.origin.x.as_f32() - x,
                272. * window.scale_factor()
            );
            assert_eq!(badge.content_mask.bounds.right(), panel.bounds.right());
            x
        })
    });
    assert!(early < mid && mid < open);
    assert_eq!([open, settled], [0., 0.]);
    cx.simulate_click(point(px(312.), px(20.)), Default::default());
    assert_eq!(widths(cx), [313., 360., 0.]);
    cx.simulate_click(point(px(314.), px(20.)), Default::default());
    assert_primary(&view, cx);
}

#[gpui::test]
fn taps_and_resizes_reflow_nested_panes_without_mutating_widths(cx: &mut TestAppContext) {
    let (view, cx) = mount(cx, layout("one"));
    assert_eq!(widths(cx), [0., 360., 0.]);
    let key = cx.update(|window, cx| {
        let app = view.read(cx);
        let key = app.drafts.active["input"].clone();
        let editor = app.composers[&key].clone();
        editor.update(cx, |field, cx| field.set_value("draft", window, cx));
        key
    });
    cx.simulate_click(point(px(20.), px(20.)), Default::default());
    assert_eq!(widths(cx), [313., 360., 0.]);
    cx.simulate_click(point(px(120.), px(20.)), Default::default());
    assert_eq!(widths(cx), [313., 360., 0.]);
    cx.simulate_click(point(px(340.), px(20.)), Default::default());
    assert_eq!(widths(cx), [0., 360., 0.]);
    cx.simulate_click(point(px(340.), px(20.)), Default::default());
    assert_eq!(widths(cx), [0., 0., 360.]);
    cx.simulate_resize(size(px(1200.), px(720.)));
    assert_eq!(widths(cx), [240., 640., 320.]);
    cx.simulate_resize(size(px(320.), px(680.)));
    assert_eq!(widths(cx), [0., 0., 320.]);
    cx.update(|window, cx| {
        view.update(cx, |app, cx| assert!(app.navigate_back(false, window, cx)))
    });
    assert_eq!(widths(cx), [0., 320., 0.]);
    cx.update(|_, cx| {
        let app = view.read(cx);
        assert_eq!(app.drafts.active["input"], key);
        assert_eq!(app.composers[&key].read(cx).value().as_ref(), "draft");
    });
}

#[gpui::test]
fn nested_page_replaces_the_entire_stage_including_its_header(cx: &mut TestAppContext) {
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    let children = &mut tree["children"][1]["children"];
    let body = children.take();
    *children = json!([
        {"type":"box","style":{"height":48,"colors":{"bg":"#ff0000"}}},
        {"type":"box","style":{"flex_grow":1},"children":body}
    ]);
    tree["children"][1]["style"]["axis"] = json!("vertical");
    let (_, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    assert_eq!(widths(cx), [360., 360., 0.]);
    cx.simulate_click(point(px(340.), px(64.)), Default::default());
    assert_eq!(widths(cx), [0., 0., 360.]);
}

#[gpui::test]
fn back_only_consumes_secondary_pane_navigation(cx: &mut TestAppContext) {
    let (app, cx) = mount(cx, layout("one"));
    let back = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| app.update(cx, |app, cx| app.navigate_back(false, window, cx)))
    };
    assert_eq!(widths(cx), [0., 360., 0.]);
    assert!(!back(cx));
    cx.simulate_click(point(px(20.), px(20.)), Default::default());
    assert_eq!(widths(cx), [313., 360., 0.]);
    assert!(back(cx));
    assert_eq!(widths(cx), [0., 360., 0.]);
    cx.simulate_click(point(px(340.), px(20.)), Default::default());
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
fn removing_the_focused_control_keeps_escape_in_the_window(cx: &mut TestAppContext) {
    use gpui::Focusable as _;
    let (view, cx) = mount(cx, layout("one"));
    assert_eq!(widths(cx), [0., 360., 0.]);
    cx.update(|window, cx| {
        let app = view.read(cx);
        let field = &app.composers[&app.drafts.active["input"]];
        window.focus(&field.focus_handle(cx), cx);
        window.draw(cx).clear(cx);
    });
    cx.update(|_, cx| {
        view.update(cx, |app, cx| {
            app.pane_state.open("c");
            cx.notify();
        })
    });
    assert_eq!(widths(cx), [0., 0., 360.]);
    cx.simulate_keystrokes("escape");
    assert_eq!(widths(cx), [0., 360., 0.]);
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
fn landscape_uses_full_stage_and_wide_panes_query_remaining_space(cx: &mut TestAppContext) {
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    tree["children"][1]["children"][0]["style"]["media"] =
        json!([{"max_width":600,"max_width_px":400}]);
    let (_, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    cx.simulate_resize(size(px(720.), px(360.)));
    assert_eq!(widths(cx), [0., 720., 0.]);
    cx.simulate_click(point(px(15.), px(15.)), Default::default());
    assert_eq!(widths(cx), [376., 720., 0.]);
    cx.simulate_resize(size(px(1160.), px(720.)));
    assert_eq!(widths(cx), [240., 400., 320.]);
    cx.simulate_resize(size(px(1200.), px(720.)));
    assert_eq!(widths(cx), [240., 640., 320.]);
}

#[test]
fn routes_validate_keys_match_explicit_dismissals_and_forward_back_payloads() {
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    tree["children"][1]["style"]["compact_pane"]["back"] = json!({"service":"test","plugin_id":"contributor","action_id":"previous","payload":{"x":1}});
    let root = serde_json::from_value(tree).unwrap();
    let mut state = PaneState::default();
    state.prepare(
        &root,
        Viewport {
            width: 360.,
            height: 600.,
            ..Default::default()
        },
    );
    let back = state.history_request(false).unwrap();
    assert_eq!(back.service, "test");
    assert_eq!(back.plugin_id, "contributor");
    assert_eq!(back.action_id, "previous");
    assert_eq!(back.payload["x"], 1);
    state.open("missing");
    assert_eq!(state.selected(), Some("b"));
    state.open("a");
    assert!(!state.handle_action(&back));
    assert_eq!(state.selected(), Some("a"));
    assert!(!state.handle_action(&UiActionReq {
        action_id: "pick".into(),
        service: "example".into(),
        ..back
    }));
    assert_eq!(state.selected(), Some("b"));
}

fn mouse_history(cx: &mut VisualTestContext, direction: gpui::NavigationDirection) -> bool {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let event = gpui::MouseDownEvent {
            button: gpui::MouseButton::Navigate(direction),
            position: point(px(480.), px(140.)),
            modifiers: Default::default(),
            click_count: 1,
            first_mouse: false,
        };
        let result = window.dispatch_event(gpui::PlatformInput::MouseDown(event), cx);
        assert_eq!(result.default_prevented, !result.propagate);
        !result.propagate
    })
}

#[gpui::test]
fn wide_mouse_history_respects_popups_but_not_composer_focus(cx: &mut TestAppContext) {
    use gpui::{
        Focusable as _,
        NavigationDirection::{Back, Forward},
    };
    let (view, cx) = mount(cx, layout("one"));
    cx.simulate_resize(size(px(1100.), px(720.)));
    assert!(!mouse_history(cx, Back));
    assert!(!mouse_history(cx, Forward));
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    for action in ["back", "forward"] {
        tree["children"][1]["style"]["compact_pane"][action] = json!({
            "service":"example","plugin_id":"contributor","action_id":action,"payload":{}
        });
    }
    cx.update(|_, cx| {
        view.update(cx, |app, cx| {
            app.ui_root = Some(Arc::new(serde_json::from_value(tree).unwrap()));
            app.open_context_menu("menu".into(), point(px(80.), px(200.)), vec![], cx);
        })
    });
    assert!(!mouse_history(cx, Forward));
    assert!(mouse_history(cx, Back));
    cx.update(|w, cx| {
        let app = view.read(cx);
        assert!(app.menus.context.is_none());
        assert!(app.pending_actions.is_empty());
        app.composers[&app.drafts.active["input"]]
            .read(cx)
            .focus_handle(cx)
            .focus(w, cx);
        assert!(app.any_text_input_focused(w, cx));
    });
    assert!(mouse_history(cx, Back));
    assert!(mouse_history(cx, Forward));
    cx.update(|_, cx| {
        let pending = &view.read(cx).pending_actions;
        assert!(pending.contains("pane-back-b"));
        assert!(pending.contains("pane-forward-b"));
    });
}

#[gpui::test]
fn extra_contributors_without_custom_openers_remain_accessible(cx: &mut TestAppContext) {
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    tree["children"].as_array_mut().unwrap().push(json!({
        "type":"box", "style":{
            "key":"extra","full_height":true,
            "compact_pane":{"label":"More","icon":"list"}
        }, "children":[{"type":"divider"}]
    }));
    let (app, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    cx.simulate_resize(size(px(320.), px(640.)));
    assert_eq!(widths(cx), [0., 320., 0.]);
    for key in ["extra", "b"] {
        cx.simulate_click(point(px(24.), px(20.)), Default::default());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            assert_eq!(app.read(cx).pane_state.selected(), Some(key));
        });
    }
}

fn stacked_layout(z: u16, dialog: bool) -> UiNode {
    let mut root = serde_json::to_value(layout("one")).unwrap();
    root["children"][1]["children"][0]["style"]["z_index"] = json!(z);
    if dialog {
        root["children"].as_array_mut().unwrap().push(json!({
            "type":"overlay", "id":"dialog", "children":[
                {"type":"box","style":{"width":340,"align":"start"},"children":[
                    {"type":"dropdown","id":"choices","label":"Choose","variant":"icon","icon":"list",
                     "items":[{"id":"next","label":"Next","service":"client.pane",
                               "action_id":"open","payload":{"key":"c"}}]}
                ]}
            ]
        }));
    }
    serde_json::from_value(root).unwrap()
}

fn assert_primary(view: &Entity<NachoApp>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| assert_eq!(view.read(cx).pane_state.selected(), Some("b")));
}

#[gpui::test]
fn context_menu_and_lightbox_block_elevated_content(cx: &mut TestAppContext) {
    for z in [1, u16::MAX] {
        let (view, cx) = mount(cx, stacked_layout(z, false));
        let button = point(px(20.), px(20.));
        cx.update(|_, cx| {
            view.update(cx, |app, cx| {
                app.open_context_menu("menu".into(), point(px(80.), px(200.)), vec![], cx);
            });
        });
        cx.simulate_click(button, Default::default());
        cx.update(|_, cx| assert!(view.read(cx).menus.context.is_none()));
        assert_primary(&view, cx);

        let image = crate::media::LightboxEntry {
            name: "test.png".into(),
            size_bytes: 0,
            image: Arc::new(gpui::Image::from_bytes(
                gpui::ImageFormat::Png,
                include_bytes!("../../../../../assets/icons/32x32.png").to_vec(),
            )),
        };
        cx.update(|_, cx| view.update(cx, |app, cx| app.open_lightbox(vec![image], 0, cx)));
        cx.simulate_click(button, Default::default());
        assert_primary(&view, cx);
        cx.update(|_, cx| view.update(cx, |app, cx| app.close_lightbox(cx)));
        cx.simulate_click(button, Default::default());
        cx.update(|_, cx| assert_eq!(view.read(cx).pane_state.selected(), Some("a")));
    }
}

#[gpui::test]
fn overlay_blocks_elevated_content_but_accepts_dropdown_selection(cx: &mut TestAppContext) {
    for z in [1, u16::MAX] {
        let (view, cx) = mount(cx, stacked_layout(z, true));
        cx.simulate_click(point(px(340.), px(20.)), Default::default());
        assert_primary(&view, cx);
        cx.simulate_click(point(px(25.), px(25.)), Default::default());
        cx.update(|_, cx| assert_eq!(view.read(cx).dropdown.id.as_deref(), Some("choices")));
        assert_primary(&view, cx);
        cx.simulate_click(point(px(80.), px(80.)), Default::default());
        cx.update(|_, cx| assert_eq!(view.read(cx).pane_state.selected(), Some("c")));
    }
}

fn finger(cx: &mut VisualTestContext, phase: gpui::TouchPhase, x: f32, y: f32) {
    cx.simulate_event(gpui::TouchEvent {
        id: gpui::TouchId(1),
        phase,
        position: point(px(x), px(y)),
        predicted_position: None,
        force: None,
    });
}

fn pan(cx: &mut VisualTestContext, x: f32, dx: f32, phase: gpui::TouchPhase) {
    cx.simulate_event(gpui::ScrollEvent {
        position: point(px(x), px(300.)),
        source: gpui::ScrollSource::Touch,
        touch_phase: phase,
        delta: gpui::ScrollDelta::Pixels(point(px(dx), px(0.))),
        ..Default::default()
    });
}

#[gpui::test]
fn reserved_edges_vertical_motion_and_cancellation_leave_primary_visible(cx: &mut TestAppContext) {
    use gpui::TouchPhase::*;
    let (view, cx) = mount(cx, layout("one"));
    assert_eq!(widths(cx), [0., 360., 0.]);
    for (x, dx, dy) in [(16., 160., 0.), (344., 160., 0.), (80., 4., 100.)] {
        finger(cx, Started, x, 300.);
        finger(cx, Moved, x + dx, 300. + dy);
        finger(cx, Ended, x + dx, 300. + dy);
        assert_primary(&view, cx);
    }
    cx.update(|_, cx| {
        view.update(cx, |app, cx| {
            app.set_system_gesture_insets(
                gpui::Edges {
                    left: px(44.),
                    right: px(44.),
                    ..Default::default()
                },
                cx,
            )
        })
    });
    for x in [40., 320.] {
        pan(cx, x, 150., Started);
        pan(cx, x, 0., Ended);
        assert_primary(&view, cx);
    }
    finger(cx, Started, 80., 300.);
    finger(cx, Moved, 240., 300.);
    assert_eq!(widths(cx), [313., 360., 0.]);
    finger(cx, Cancelled, 240., 300.);
    assert_eq!(widths(cx), [0., 360., 0.]);
    assert_primary(&view, cx);
}

fn check_reveal(cx: &mut VisualTestContext, expected: f32) {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let quads = window.painted_quads();
        let quad = |color| {
            quads
                .iter()
                .find(|q| q.background.as_solid() == Some(rgb(color).into()))
                .unwrap()
        };
        let panel = quad(0xff0000);
        let badge = quad(0xffff00);
        assert_eq!(
            panel.bounds.right().as_f32(),
            expected * window.scale_factor()
        );
        assert_eq!(
            badge.bounds.origin.x.as_f32() - panel.bounds.origin.x.as_f32(),
            272. * window.scale_factor()
        );
        assert_eq!(badge.content_mask.bounds.right(), panel.bounds.right());
    });
}

#[gpui::test]
fn live_translation_carries_children_and_scrim_drag_closes(cx: &mut TestAppContext) {
    use gpui::TouchPhase::*;
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    tree["children"][0]["children"] = json!([
        {"type":"box","style":{"key":"marker","layout_transition":{"duration_ms":160},
        "position":{"kind":"absolute","left":272,"top":12},
        "width":24,"height":20,"colors":{"bg":"#ffff00"}}}
    ]);
    let (view, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    widths(cx);
    finger(cx, Started, 80., 300.);
    finger(cx, Moved, 230., 300.);
    check_reveal(cx, 140.);
    assert_primary(&view, cx);
    finger(cx, Moved, 260., 300.);
    check_reveal(cx, 170.);
    finger(cx, Ended, 260., 300.);
    check_reveal(cx, 313.);
    finger(cx, Started, 323., 300.);
    finger(cx, Moved, 213., 300.);
    check_reveal(cx, 213.);
    finger(cx, Moved, 143., 300.);
    check_reveal(cx, 143.);
    finger(cx, Ended, 143., 300.);
    assert_primary(&view, cx);
    assert_eq!(widths(cx), [0., 360., 0.]);
}

#[gpui::test]
fn fast_short_flicks_override_distance_but_pauses_snap_back(cx: &mut TestAppContext) {
    use gpui::TouchPhase::*;
    use std::time::{Duration, Instant};
    let (view, cx) = mount(cx, layout("one"));
    widths(cx);
    for (dx, ms, open) in [(64., 160, false), (64., 40, true), (-64., 40, false)] {
        cx.update(|_, cx| {
            view.update(cx, |app, _| {
                app.pane_state.touch_start = Some(Instant::now() - Duration::from_millis(ms));
            })
        });
        pan(cx, 150., dx, Started);
        pan(cx, 150., 0., Ended);
        cx.update(|_, cx| assert_eq!(view.read(cx).pane_state.drawer_selected(), open));
        assert_eq!(widths(cx)[0], if open { 313. } else { 0. });
    }
}

#[gpui::test]
fn grabbing_opening_spring_preserves_intermediate_position(cx: &mut TestAppContext) {
    use gpui::TouchPhase::*;
    use std::time::{Duration, Instant};
    let (view, cx) = mount(cx, layout("one"));
    widths(cx);
    cx.update(|_, cx| {
        cx.set_reduce_motion(false);
        view.update(cx, |app, _| {
            app.pane_state.open("a");
            app.pane_state
                .drawer
                .rewind(Instant::now() - Duration::from_millis(70));
        });
    });
    pan(cx, 210., -10., Started);
    cx.update(|_, cx| {
        view.update(cx, |app, _| {
            let (p, _, moving) = app.pane_state.drawer.frame(Instant::now(), 313., false);
            assert!(!moving && (0.35..0.95).contains(&p));
        })
    });
    std::thread::sleep(Duration::from_millis(16));
    pan(cx, 210., -170., Moved);
    pan(cx, 210., 0., Ended);
    assert_primary(&view, cx);
}

#[gpui::test]
fn nested_scroll_and_overlay_win_before_drawer(cx: &mut TestAppContext) {
    use gpui::TouchPhase::*;
    for overlay in [false, true] {
        let mut tree = serde_json::to_value(layout("one")).unwrap();
        if overlay {
            tree["children"].as_array_mut().unwrap().push(json!({"type":"overlay","id":"modal","children":[{"type":"text","value":"dialog"}]}));
        } else {
            tree["children"][1]["children"][0]["children"] = json!([{"type":"box","style":{"overflow":"scroll_x","height":500,"full_width":true},"children":[{"type":"box","style":{"width":800,"height":450}}]}]);
        }
        let (view, cx) = mount(cx, serde_json::from_value(tree).unwrap());
        widths(cx);
        pan(cx, 80., 170., Started);
        pan(cx, 80., 0., Ended);
        assert_primary(&view, cx);
    }
}

#[gpui::test]
fn focused_field_and_popup_do_not_yield_to_drawer(cx: &mut TestAppContext) {
    use gpui::{Focusable as _, TouchPhase::*};
    let (view, cx) = mount(cx, layout("one"));
    widths(cx);
    cx.update(|w, cx| {
        let state = view.read(cx);
        state.composers[&state.drafts.active["input"]]
            .read(cx)
            .focus_handle(cx)
            .focus(w, cx);
    });
    pan(cx, 80., 170., Started);
    pan(cx, 80., 0., Ended);
    assert_primary(&view, cx);
    cx.update(|w, cx| {
        view.update(cx, |app, cx| {
            assert!(app.any_text_input_focused(w, cx));
            app.focus_handle.focus(w, cx);
            app.open_context_menu("menu".into(), point(px(80.), px(200.)), vec![], cx);
        })
    });
    pan(cx, 80., 170., Started);
    pan(cx, 80., 0., Ended);
    assert_primary(&view, cx);
}

#[gpui::test]
fn hold_menu_retains_its_contact(cx: &mut TestAppContext) {
    use gpui::TouchPhase::*;
    let mut tree = serde_json::to_value(layout("one")).unwrap();
    let header = &mut tree["children"][1]["children"][0]["children"][0];
    header["children"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"type":"box","style":{"width":60,"height":40}}));
    header["children"][1]["hold_menu"] = json!([
        {"id":"alternative","label":"Alternative","action_id":"pick"}
    ]);
    let (view, cx) = mount(cx, serde_json::from_value(tree).unwrap());
    widths(cx);
    finger(cx, Started, 80., 20.);
    cx.update(|_, cx| assert!(view.read(cx).menus.hold.active()));
    pan(cx, 80., 160., Started);
    pan(cx, 80., 0., Ended);
    assert_primary(&view, cx);
    finger(cx, Cancelled, 80., 20.);
}
