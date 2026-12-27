#![allow(clippy::unwrap_used, clippy::expect_used)]

use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use nacho_contracts::ui::{
    Axis, ButtonVariant, LOCAL_FORM, NodeStyle, ScrollMode, UiActionReq, UiNode, UiSnapshot,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::mpsc;

use crate::events::{EventOutcome, handle_key, handle_mouse};
use crate::render::render_snapshot;
use crate::state::TuiState;
use crate::transport::boot_in_process;

fn render_to_string(snapshot: &UiSnapshot, state: &mut TuiState, w: u16, h: u16) -> String {
    let backend = TestBackend::new(w, h);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| {
            let area = frame.area();
            render_snapshot(snapshot, area, frame.buffer_mut(), state);
        })
        .expect("draw");
    let buf = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(usize::from(h));
    for y in 0..h {
        let mut line = String::with_capacity(usize::from(w));
        for x in 0..w {
            line.push_str(buf[(x, y)].symbol());
        }
        lines.push(line);
    }
    lines.join("\n")
}

fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn click(col: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn wheel(col: u16, row: u16, up: bool) -> MouseEvent {
    MouseEvent {
        kind: if up {
            MouseEventKind::ScrollUp
        } else {
            MouseEventKind::ScrollDown
        },
        column: col,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn composer_typing_and_enter_dispatches_fields_and_clears() {
    let snapshot = UiSnapshot {
        root: Some(UiNode::Composer {
            field_id: "prompt".to_owned(),
            placeholder: "Type here".to_owned(),
            service: "svc.chat".to_owned(),
            plugin_id: "demo.chat".to_owned(),
            action_id: "send_prompt".to_owned(),
            supports_audio: false,
            dictation: None,
            supports_attachments: false,
            attachment_scope: None,
            attachment_hint: None,
            bottom_left: Vec::new(),
            bottom_right: vec![UiNode::ActionButton {
                hold_menu: Vec::new(),
                id: "send-btn".to_owned(),
                label: Some("Send".to_owned()),
                icon: Some("arrow-up".to_owned()),
                tooltip: None,
                variant: ButtonVariant::CircleSend,
                service: "svc.chat".to_owned(),
                plugin_id: "demo.chat".to_owned(),
                action_id: "send_prompt".to_owned(),
                payload: json!({}),
                field_ids: vec!["prompt".to_owned()],
                disabled: false,
                loading: false,
            }],
            suggest: Vec::new(),
            submit_bindings: None,
        }),
        ..UiSnapshot::default()
    };
    let mut state = TuiState::default();
    let screen = render_to_string(&snapshot, &mut state, 60, 8);
    assert!(screen.contains("Type here"));
    assert!(state.is_input_focused());

    for ch in "hello".chars() {
        let out = handle_key(press(KeyCode::Char(ch), KeyModifiers::NONE), &snapshot, &mut state);
        assert!(matches!(out, EventOutcome::Redraw));
    }
    let submitted = handle_key(press(KeyCode::Enter, KeyModifiers::NONE), &snapshot, &mut state);
    match submitted {
        EventOutcome::Dispatch(req) => {
            assert_eq!(req.service, "svc.chat");
            assert_eq!(req.action_id, "send_prompt");
            assert_eq!(req.payload["fields"]["prompt"], "hello");
            assert!(state.input_text("prompt").is_empty());
            let token = state.begin(snapshot.root.as_ref(), &req);
            state.finish(token, false);
            assert_eq!(state.input_text("prompt"), "hello");
            state.inputs.get_mut("prompt").unwrap().clear();
            let token = state.begin(snapshot.root.as_ref(), &req);
            state.ensure_input("prompt", "").insert_str("new");
            state.finish(token, false);
            assert_eq!(state.input_text("prompt"), "new");
        }
        other => panic!("expected dispatch, got {other:?}"),
    }
}

fn enter_local_form(snapshot: &UiSnapshot, state: &mut TuiState) -> Option<UiActionReq> {
    let enter = press(KeyCode::Enter, KeyModifiers::NONE);
    let EventOutcome::Dispatch(req) = handle_key(enter, snapshot, state) else {
        panic!("expected a local form action");
    };
    assert_eq!(req.service, LOCAL_FORM);
    state.forms.handle(&req).expect("valid form input")
}

#[test]
fn local_form_enter_advances_text_and_submits_custom_choice() {
    let root = serde_json::from_value(json!({
        "type": "box",
        "style": {"local_form": {
            "initial": 0, "next_id": "next", "back_id": "back",
            "submit": {"service": "svc.form", "action_id": "send"},
            "pages": [
                {"id": "name", "input": {
                    "type": "text", "field_id": "name-field", "value": "", "required": true
                }},
                {"id": "color", "input": {
                    "type": "choice", "multiple": false, "min": 1, "max": 1,
                    "options": [{
                        "id": "other", "value": "", "selected": false,
                        "text_input": {"type": "text_input", "field_id": "color-field"}
                    }]
                }, "children": [{
                    "type": "clickable", "id": "other", "action_id": "select",
                    "children": [{"type": "text", "value": "Other"}]
                }]}
            ]
        }},
        "children": [{"type": "text_input", "field_id": "name-field"}]
    }))
    .expect("form");
    let snapshot = UiSnapshot {
        root: Some(root),
        ..UiSnapshot::default()
    };
    let mut state = TuiState::default();
    let key =
        |code, state: &mut TuiState| handle_key(press(code, KeyModifiers::NONE), &snapshot, state);
    render_to_string(&snapshot, &mut state, 60, 10);
    key(KeyCode::Char('A'), &mut state);
    assert!(enter_local_form(&snapshot, &mut state).is_none());
    let page = render_to_string(&snapshot, &mut state, 60, 10);
    assert!(page.contains("Other"), "{page}");
    assert!(enter_local_form(&snapshot, &mut state).is_none());
    render_to_string(&snapshot, &mut state, 60, 10);
    key(KeyCode::Tab, &mut state);
    for ch in "blue".chars() {
        key(KeyCode::Char(ch), &mut state);
    }
    let submission = enter_local_form(&snapshot, &mut state).expect("submit");
    assert_eq!(submission.action_id, "send");
    assert_eq!(
        submission.payload["answers"],
        json!([
            {"step_id": "name", "text": "A"},
            {"step_id": "color", "text": "blue"}
        ])
    );
}

#[test]
fn virtualized_scroll_pins_tail_scrolls_and_translates_hits() {
    let children: Vec<UiNode> = (0..30)
        .map(|idx| UiNode::ActionButton {
            hold_menu: Vec::new(),
            id: format!("row-{idx}"),
            label: Some(format!("Row {idx}")),
            icon: None,
            tooltip: None,
            variant: ButtonVariant::Ghost,
            service: "svc.list".to_owned(),
            plugin_id: "p.list".to_owned(),
            action_id: format!("pick_{idx}"),
            payload: json!({ "idx": idx }),
            field_ids: Vec::new(),
            disabled: false,
            loading: false,
        })
        .collect();
    let snapshot = UiSnapshot {
        root: Some(UiNode::Scroll {
            id: "feed".to_owned(),
            style: NodeStyle {
                axis: Axis::Vertical,
                flex_grow: Some(1),
                ..NodeStyle::default()
            },
            mode: ScrollMode::VirtualizedTail,
            on_near_start: None,
            on_near_end: None,
            children,
        }),
        ..UiSnapshot::default()
    };
    let mut state = TuiState::default();
    let bottom_view = render_to_string(&snapshot, &mut state, 40, 6);
    assert!(bottom_view.contains("Row 29"));
    assert!(!bottom_view.contains("Row 0"));

    let clicked = handle_mouse(click(2, 5), &mut state);
    match clicked {
        EventOutcome::Dispatch(req) => assert_eq!(req.action_id, "pick_29"),
        other => panic!("expected pick_29, got {other:?}"),
    }

    let scrolled = handle_mouse(wheel(5, 2, true), &mut state);
    assert!(matches!(scrolled, EventOutcome::Redraw));
    let moved_view = render_to_string(&snapshot, &mut state, 40, 6);
    assert!(moved_view.contains("Row 26"));
}

async fn live_workspace_snapshot(transport: &crate::transport::UiTransport) -> UiSnapshot {
    let snapshot = transport.get_ui_snapshot().await.expect("snapshot");
    let mut probe = TuiState::default();
    let _ = render_to_string(&snapshot, &mut probe, 120, 30);
    if let Some(action) = probe.hit_regions.iter().find_map(|hit| match &hit.action {
        crate::state::HitAction::Dispatch(spec) if spec.action_id == "local" => {
            Some(spec.into_request(json!({})))
        }
        _ => None,
    }) {
        let _ = transport.dispatch_ui_action(&action).await.expect("skip");
        return transport.get_ui_snapshot().await.expect("after skip");
    }
    snapshot
}

#[tokio::test]
async fn navigates_live_views_and_renders_chat_settings_and_plugins() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let transport = boot_in_process(None, false, tx).await.expect("boot");
    let mut state = TuiState::default();

    let hero = live_workspace_snapshot(&transport).await;
    let hero_frame = render_to_string(&hero, &mut state, 120, 30);
    assert!(
        hero_frame.contains("What should we") && hero_frame.contains("build?"),
        "{hero_frame}"
    );

    let to_settings = nacho_contracts::ui::UiActionReq {
        surface_id: "test".to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        service: "service.ui.shell".to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "settings" }),
    };
    let _ = transport.dispatch_ui_action(&to_settings).await.expect("settings");
    let settings = transport.get_ui_snapshot().await.expect("settings snap");
    let settings_frame = render_to_string(&settings, &mut state, 120, 30);
    assert!(settings_frame.contains("Agents"));

    let to_plugins = nacho_contracts::ui::UiActionReq {
        surface_id: "test".to_owned(),
        plugin_id: "nacho.ui.shell".to_owned(),
        service: "service.ui.shell".to_owned(),
        action_id: "set_view".to_owned(),
        payload: json!({ "view": "plugins" }),
    };
    let _ = transport.dispatch_ui_action(&to_plugins).await.expect("plugins");
    let plugins = transport.get_ui_snapshot().await.expect("plugins snap");
    let plugins_frame = render_to_string(&plugins, &mut state, 120, 30);
    assert!(plugins_frame.contains("Customize"));
    if std::env::var_os("NACHO_TUI_DUMP").is_some() {
        eprintln!("=== HERO ===\n{hero_frame}\n=== SETTINGS ===\n{settings_frame}\n=== PLUGINS ===\n{plugins_frame}");
    }
}

#[test]
fn text_area_edits_initial_value_and_scrolls_to_cursor() {
    let snapshot = UiSnapshot {
        root: Some(UiNode::TextArea {
            field_id: "doc".into(),
            placeholder: String::new(),
            value: "first".into(),
        }),
        ..UiSnapshot::default()
    };
    let mut state = TuiState::default();
    render_to_string(&snapshot, &mut state, 36, 5);
    handle_key(press(KeyCode::Enter, KeyModifiers::NONE), &snapshot, &mut state);
    crate::events::handle_paste("second\r\nthird\nfourth", &mut state);
    let screen = render_to_string(&snapshot, &mut state, 36, 5);
    assert!(screen.contains("fourth"));
    assert_eq!(state.input_text("doc"), "first\nsecond\nthird\nfourth");
    handle_key(press(KeyCode::Up, KeyModifiers::NONE), &snapshot, &mut state);
    handle_key(press(KeyCode::Char('!'), KeyModifiers::NONE), &snapshot, &mut state);
    assert_eq!(state.input_text("doc"), "first\nsecond\nthird!\nfourth");
}
