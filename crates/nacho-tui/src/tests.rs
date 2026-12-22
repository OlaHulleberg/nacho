#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use nacho_contracts::ui::{
    Axis, ButtonVariant, ComposerBinding, DropdownItem, DropdownSidePanel, KeybindingScope,
    MenuDivider, MenuPlacement, NodeStyle, ScrollMode, ThemePatch, UiActionTarget, UiKeybinding,
    UiNode, UiSnapshot, UiTone,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::mpsc;

use crate::client::{EndpointKind, ws_url_for_local};
use crate::events::{EventOutcome, handle_key, handle_mouse};
use crate::input::InputBuffer;
use crate::keybindings::match_keybinding;
use crate::markdown;
use crate::render::render_snapshot;
use crate::state::TuiState;
use crate::theme::{Palette, parse_hex_color};
use crate::transport::{LaunchMode, boot_in_process, parse_launch_args};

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
fn launch_args_and_ws_urls_parse_cleanly() {
    assert_eq!(
        parse_launch_args(["--memory".to_owned()]),
        LaunchMode::InProcess {
            db_path: None,
            safe_mode: false,
        }
    );
    assert_eq!(
        parse_launch_args([
            "--db".to_owned(),
            "/tmp/nacho.sqlite".to_owned(),
            "--safe-mode".to_owned(),
        ]),
        LaunchMode::InProcess {
            db_path: Some(PathBuf::from("/tmp/nacho.sqlite")),
            safe_mode: true,
        }
    );
    assert_eq!(
        parse_launch_args([
            "--remote".to_owned(),
            "http://127.0.0.1:7420/rpc".to_owned(),
        ]),
        LaunchMode::Remote(EndpointKind::Local(
            "http://127.0.0.1:7420/rpc".to_owned()
        ))
    );
    assert_eq!(
        ws_url_for_local("http://127.0.0.1:7420/rpc").as_deref(),
        Some("ws://127.0.0.1:7420/ws")
    );
}

#[test]
fn theme_and_markdown_render_cleanly() {
    let palette = Palette::from_patch(&ThemePatch {
        mode: Some("light".to_owned()),
        accent: Some("#ff6b2c".to_owned()),
        ..ThemePatch::default()
    });
    assert!(palette.is_light);
    assert_eq!(palette.accent, parse_hex_color("#ff6b2c").unwrap());
    let lines = markdown::render_lines(
        "# Title\n\n- **Bold** and `code`\n```rust\nfn main() {}\n```",
        40,
        &palette,
    );
    assert!(lines.len() >= 4);
}

#[test]
fn emoji_editing_and_wrapping_preserve_graphemes() {
    for emoji in ["👍🏽", "👩‍💻", "🇳🇴", "❤️", "1️⃣"] {
        let mut buf = InputBuffer::from_initial(&format!("a{emoji}b"));
        buf.move_left();
        assert_eq!(buf.cursor_line_col(), (0, 3));
        assert_eq!(buf.masked_text(), "•••");
        assert_eq!(buf.masked_cursor_col(), 2);
        buf.move_left();
        assert_eq!(buf.cursor_line_col(), (0, 1));
        buf.delete();
        assert_eq!(buf.text(), "ab");
        buf.insert_str(emoji);
        buf.move_left();
        buf.move_right();
        buf.backspace();
        assert_eq!(buf.text(), "ab");
        assert_eq!(
            markdown::wrap_plain(&format!("a{emoji}b"), 2),
            ["a", emoji, "b"]
        );
        assert_eq!(
            markdown::truncate(&format!("{emoji}ab"), 3),
            format!("{emoji}…")
        );
    }
}

#[test]
fn inserting_a_joiner_keeps_the_caret_after_the_new_emoji() {
    let mut buf = InputBuffer::from_initial("👩💻");
    buf.move_left();
    buf.insert_char('\u{200d}');
    assert_eq!(buf.text(), "👩‍💻");
    buf.backspace();
    assert!(buf.is_empty());
}

#[test]
fn input_buffer_and_keybinding_scoping_work() {
    let mut buf = InputBuffer::default();
    buf.insert_str("hello world");
    buf.delete_word_back();
    assert_eq!(buf.text(), "hello ");
    buf.insert_char('\n');
    buf.insert_str("next");
    assert_eq!(buf.cursor_line_col(), (1, 4));
    assert_eq!(buf.masked_text().chars().count(), buf.text().chars().count());

    let bindings = vec![
        UiKeybinding {
            id: "next".to_owned(),
            plugin_id: "p".to_owned(),
            chord: "j".to_owned(),
            scope: KeybindingScope::OutsideInputs,
            service: "svc".to_owned(),
            action_id: "next".to_owned(),
            payload: json!({}),
            priority: 10,
        },
        UiKeybinding {
            id: "palette".to_owned(),
            plugin_id: "p".to_owned(),
            chord: "cmd+k".to_owned(),
            scope: KeybindingScope::Global,
            service: "svc".to_owned(),
            action_id: "palette".to_owned(),
            payload: json!({}),
            priority: 20,
        },
    ];
    assert!(match_keybinding(&bindings, press(KeyCode::Char('j'), KeyModifiers::NONE), false).is_some());
    assert!(match_keybinding(&bindings, press(KeyCode::Char('j'), KeyModifiers::NONE), true).is_none());
    assert!(match_keybinding(&bindings, press(KeyCode::Char('k'), KeyModifiers::CONTROL), true).is_some());
}

#[test]
fn plain_disclosure_keeps_its_arrow_after_the_title() {
    let snapshot = UiSnapshot {
        root: Some(UiNode::Collapsible {
            id: "details".into(),
            title: "Long details".into(),
            subtitle: None,
            trailing: None,
            icon: None,
            tone: UiTone::Muted,
            default_open: false,
            live: false,
            children: Vec::new(),
        }),
        ..UiSnapshot::default()
    };
    let mut state = TuiState::default();
    assert!(render_to_string(&snapshot, &mut state, 20, 2).contains("Long details ▸"));
    assert!(render_to_string(&snapshot, &mut state, 10, 2).contains("… ▸"));
}

#[test]
fn narrow_disclosure_keeps_svg_glyph_and_status() {
    let snapshot = UiSnapshot {
        root: Some(UiNode::Collapsible {
            id: "item".into(),
            title: "A long title that exceeds the viewport".into(),
            subtitle: None,
            trailing: Some("failed".into()),
            icon: Some(r#"<svg data-glyph="λ"><path d="M1 1h2"/></svg>"#.into()),
            tone: UiTone::Danger,
            default_open: false,
            live: false,
            children: Vec::new(),
        }),
        ..UiSnapshot::default()
    };
    let screen = render_to_string(&snapshot, &mut TuiState::default(), 24, 2);
    assert!(screen.contains("▸ λ A long"));
    assert!(screen.contains("… (failed)"));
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
        }
        other => panic!("expected dispatch, got {other:?}"),
    }
    assert!(state.input_text("prompt").is_empty());
}

#[test]
fn composer_enter_and_tab_bindings_dispatch_their_targets() {
    let binding = |chord: &str, mode: &str| ComposerBinding {
        chord: chord.to_owned(),
        label: mode.to_owned(),
        target: UiActionTarget {
            service: "svc.chat".to_owned(),
            plugin_id: "demo.chat".to_owned(),
            action_id: "send_prompt".to_owned(),
            payload: json!({ "followup_mode": mode }),
        },
    };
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
            bottom_right: Vec::new(),
            suggest: Vec::new(),
            submit_bindings: Some(vec![
                binding("Enter", "steer"),
                binding("Tab", "queue"),
            ]),
        }),
        ..UiSnapshot::default()
    };
    let mut state = TuiState::default();
    let _ = render_to_string(&snapshot, &mut state, 60, 8);
    for ch in "first".chars() {
        let _ = handle_key(press(KeyCode::Char(ch), KeyModifiers::NONE), &snapshot, &mut state);
    }
    match handle_key(press(KeyCode::Tab, KeyModifiers::NONE), &snapshot, &mut state) {
        EventOutcome::Dispatch(req) => {
            assert_eq!(req.action_id, "send_prompt");
            assert_eq!(req.payload["followup_mode"], "queue");
            assert_eq!(req.payload["fields"]["prompt"], "first");
        }
        other => panic!("expected queue dispatch, got {other:?}"),
    }
    assert!(state.input_text("prompt").is_empty());
    for ch in "second".chars() {
        let _ = handle_key(press(KeyCode::Char(ch), KeyModifiers::NONE), &snapshot, &mut state);
    }
    match handle_key(press(KeyCode::Enter, KeyModifiers::NONE), &snapshot, &mut state) {
        EventOutcome::Dispatch(req) => {
            assert_eq!(req.payload["followup_mode"], "steer");
            assert_eq!(req.payload["fields"]["prompt"], "second");
        }
        other => panic!("expected steer dispatch, got {other:?}"),
    }
}

fn sample_side_panel() -> DropdownSidePanel {
    DropdownSidePanel {
        title: "Reasoning".to_owned(),
        subtitle: None,
        items: vec![DropdownItem {
            id: "r-high".to_owned(),
            label: "High".to_owned(),
            subtitle: None,
            icon: None,
            badge: None,
            group: None,
            group_icon: None,
            subgroup: None,
            subgroup_icon: None,
            detail: None,
            divider: MenuDivider::None,
            active: false,
            disabled: false,
            tone: UiTone::Default,
            service: "svc.m".to_owned(),
            plugin_id: "p.m".to_owned(),
            action_id: "set_reasoning".to_owned(),
            payload: json!({ "level": "high" }),
            pin: None,
        }],
        footer_picker: None,
    }
}

fn sample_dropdown_snapshot() -> UiSnapshot {
    UiSnapshot {
        root: Some(UiNode::Dropdown {
            search_placeholder: None,
            id: "model-dd".to_owned(),
            label: "Model".to_owned(),
            subtitle: None,
            icon: Some("sparkles".to_owned()),
            avatar: None,
            status_tone: None,
            variant: ButtonVariant::Secondary,
            trigger_style: Default::default(),
            placement: MenuPlacement::Bottom,
            menu_animation: None,
            items: vec![DropdownItem {
                id: "m1".to_owned(),
                label: "Model A".to_owned(),
                subtitle: None,
                icon: None,
                badge: None,
                group: Some("Providers".to_owned()),
                group_icon: None,
                subgroup: None,
                subgroup_icon: None,
                detail: None,
                divider: MenuDivider::None,
                active: true,
                disabled: false,
                tone: UiTone::Default,
                service: "svc.m".to_owned(),
                plugin_id: "p.m".to_owned(),
                action_id: "set_model".to_owned(),
                payload: json!({ "model": "a" }),
                pin: None,
            }],
            side_panel: Some(sample_side_panel()),
            header_action: None,
            rail_actions: Vec::new(),
            on_open_action: None,
        }),
        ..UiSnapshot::default()
    }
}

#[test]
fn dropdown_subtitle_is_muted_and_yields_to_the_label_in_narrow_layouts() {
    use ratatui::{buffer::Buffer, layout::Rect};

    let mut snapshot = sample_dropdown_snapshot();
    if let Some(UiNode::Dropdown { icon, subtitle, .. }) = &mut snapshot.root {
        *icon = None;
        *subtitle = Some("High".into());
    }
    let mut state = TuiState::default();
    let width = crate::measure::measure_width(snapshot.root.as_ref().unwrap(), &state);
    assert_eq!(width, 14);
    let area = Rect::new(0, 0, width, 1);
    let mut buf = Buffer::empty(area);
    let palette = Palette::from_patch(&snapshot.theme);
    render_snapshot(&snapshot, area, &mut buf, &mut state);
    assert_eq!(buf[(1, 0)].fg, palette.text);
    assert_eq!(buf[(7, 0)].symbol(), "H");
    assert_eq!(buf[(7, 0)].fg, palette.muted);
    assert_eq!(buf[(12, 0)].symbol(), "▾");

    state.focused_id = Some("model-dd".into());
    render_snapshot(&snapshot, area, &mut buf, &mut state);
    assert_eq!(buf[(7, 0)].fg, palette.accent);
    assert_eq!(render_to_string(&snapshot, &mut state, 7, 1), "Model ▾");
}

#[test]
fn dropdown_opens_navigates_side_panel_and_dispatches() {
    let snapshot = sample_dropdown_snapshot();
    let mut state = TuiState::default();
    let _ = render_to_string(&snapshot, &mut state, 80, 20);
    let open = handle_mouse(click(2, 0), &mut state);
    assert!(matches!(open, EventOutcome::Redraw));
    let popup_screen = render_to_string(&snapshot, &mut state, 80, 20);
    assert!(popup_screen.contains("Model A"));
    assert!(popup_screen.contains("Reasoning"));

    let _ = handle_key(press(KeyCode::Right, KeyModifiers::NONE), &snapshot, &mut state);
    let selected = handle_key(press(KeyCode::Enter, KeyModifiers::NONE), &snapshot, &mut state);
    match selected {
        EventOutcome::Dispatch(req) => {
            assert_eq!(req.action_id, "set_reasoning");
            assert_eq!(req.payload["level"], "high");
        }
        other => panic!("expected dispatch, got {other:?}"),
    }
    assert!(state.open_dropdown.is_none());
}

#[test]
fn dropdown_header_action_keeps_open_and_rail_action_closes() {
    let mut snapshot = sample_dropdown_snapshot();
    if let Some(UiNode::Dropdown {
        header_action,
        rail_actions,
        ..
    }) = snapshot.root.as_mut()
    {
        *header_action = Some(nacho_contracts::ui::DropdownAction {
            id: "dd-refresh".to_owned(),
            icon: "refresh-cw".to_owned(),
            tooltip: "Refresh items".to_owned(),
            spin_while_pending: true,
            keep_open: true,
            service: "svc.m".to_owned(),
            plugin_id: "p.m".to_owned(),
            action_id: "refresh".to_owned(),
            payload: json!({}),
        });
        *rail_actions = vec![nacho_contracts::ui::DropdownAction {
            id: "dd-config".to_owned(),
            icon: "sliders-horizontal".to_owned(),
            tooltip: "Configure".to_owned(),
            spin_while_pending: false,
            keep_open: false,
            service: "svc.shell".to_owned(),
            plugin_id: "p.m".to_owned(),
            action_id: "configure".to_owned(),
            payload: json!({}),
        }];
    }
    let mut state = TuiState::default();
    let _ = render_to_string(&snapshot, &mut state, 80, 20);
    let _ = handle_mouse(click(2, 0), &mut state);
    let popup_screen = render_to_string(&snapshot, &mut state, 80, 20);
    assert!(popup_screen.contains("Refresh items"));
    assert!(popup_screen.contains("Configure"));

    let refresh = handle_key(press(KeyCode::Char('r'), KeyModifiers::NONE), &snapshot, &mut state);
    match refresh {
        EventOutcome::Dispatch(req) => assert_eq!(req.action_id, "refresh"),
        other => panic!("expected refresh dispatch, got {other:?}"),
    }
    assert!(state.open_dropdown.is_some());

    let rail_hit = state
        .hit_regions
        .iter()
        .find(|region| region.id == "dd-action:dd-config")
        .expect("rail action hit region")
        .rect;
    let config = handle_mouse(click(rail_hit.x, rail_hit.y), &mut state);
    match config {
        EventOutcome::Dispatch(req) => assert_eq!(req.action_id, "configure"),
        other => panic!("expected configure dispatch, got {other:?}"),
    }
    assert!(state.open_dropdown.is_none());
}

#[test]
fn dropdown_on_open_action_dispatches_and_keeps_menu_open() {
    let mut snapshot = sample_dropdown_snapshot();
    if let Some(UiNode::Dropdown { on_open_action, .. }) = snapshot.root.as_mut() {
        *on_open_action = Some(nacho_contracts::ui::DropdownAction {
            id: "dd-sync".to_owned(),
            icon: "refresh-cw".to_owned(),
            tooltip: "Sync".to_owned(),
            spin_while_pending: false,
            keep_open: true,
            service: "svc.m".to_owned(),
            plugin_id: "p.m".to_owned(),
            action_id: "sync_stale".to_owned(),
            payload: json!({}),
        });
    }
    let mut state = TuiState::default();
    let _ = render_to_string(&snapshot, &mut state, 80, 20);
    let open = handle_mouse(click(2, 0), &mut state);
    match open {
        EventOutcome::Dispatch(req) => assert_eq!(req.action_id, "sync_stale"),
        other => panic!("expected sync_stale dispatch, got {other:?}"),
    }
    assert!(state.open_dropdown.is_some());
}

fn sample_pinned_dropdown_item(
    id: &str,
    label: &str,
    active: bool,
    pinned: bool,
) -> nacho_contracts::ui::DropdownItem {
    use nacho_contracts::ui::{DropdownItem, DropdownPin, MenuDivider};
    DropdownItem {
        id: id.to_owned(),
        label: label.to_owned(),
        subtitle: None,
        icon: None,
        badge: None,
        group: Some("GroupA".to_owned()),
        group_icon: None,
        subgroup: None,
        subgroup_icon: None,
        detail: None,
        divider: MenuDivider::None,
        active,
        disabled: false,
        tone: UiTone::Default,
        service: "svc.m".to_owned(),
        plugin_id: "p.m".to_owned(),
        action_id: "pick".to_owned(),
        payload: json!({ "id": id }),
        pin: Some(DropdownPin {
            pinned,
            action_id: "pin".to_owned(),
            payload: json!({}),
        }),
    }
}

#[test]
fn dropdown_orders_pinned_items_first_under_pinned_section() {
    let mut snapshot = sample_dropdown_snapshot();
    if let Some(UiNode::Dropdown { items, .. }) = snapshot.root.as_mut() {
        *items = vec![
            sample_pinned_dropdown_item("m1", "Item Alpha", false, false),
            sample_pinned_dropdown_item("m2", "Item Beta", true, true),
        ];
    }
    let mut state = TuiState::default();
    let _ = render_to_string(&snapshot, &mut state, 80, 20);
    let _ = handle_mouse(click(2, 0), &mut state);
    let rendered = render_to_string(&snapshot, &mut state, 80, 20);
    let pinned_pos = rendered.find("Pinned").expect("Pinned header");
    let beta_pos = rendered.find("Item Beta").expect("pinned item");
    let group_pos = rendered.find("GroupA").expect("GroupA header");
    let alpha_pos = rendered.find("Item Alpha").expect("unpinned item");
    assert!(pinned_pos < beta_pos && beta_pos < group_pos && group_pos < alpha_pos);
}

#[test]
fn virtualized_scroll_pins_tail_scrolls_and_translates_hits() {
    let children: Vec<UiNode> = (0..30)
        .map(|idx| UiNode::ActionButton {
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

#[test]
fn overlay_dismisses_on_escape() {
    let snapshot = UiSnapshot {
        root: Some(UiNode::Box {
            style: NodeStyle::default(),
            children: vec![
                UiNode::Text {
                    value: "Behind".to_owned(),
                    tone: UiTone::Default,
                    bold: false,
                },
                UiNode::Overlay {
                    id: "modal".to_owned(),
                    dim_backdrop: true,
                    dismiss: Some(UiActionTarget {
                        service: "svc.modal".to_owned(),
                        plugin_id: "p.modal".to_owned(),
                        action_id: "close".to_owned(),
                        payload: json!({}),
                    }),
                    children: vec![UiNode::Text {
                        value: "Modal Body".to_owned(),
                        tone: UiTone::Accent,
                        bold: true,
                    }],
                },
            ],
        }),
        ..UiSnapshot::default()
    };
    let mut state = TuiState::default();
    let screen = render_to_string(&snapshot, &mut state, 60, 16);
    assert!(screen.contains("Modal Body"));
    assert!(state.has_overlay);
    let out = handle_key(press(KeyCode::Esc, KeyModifiers::NONE), &snapshot, &mut state);
    match out {
        EventOutcome::Dispatch(req) => assert_eq!(req.action_id, "close"),
        other => panic!("expected close dispatch, got {other:?}"),
    }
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
async fn renders_live_in_process_kernel_snapshot_at_desktop_and_tiny_sizes() {
    let (tx, _rx) = mpsc::unbounded_channel();
    let transport = boot_in_process(None, false, tx).await.expect("boot");
    let snapshot = live_workspace_snapshot(&transport).await;
    assert!(snapshot.root.is_some());

    let mut state = TuiState::default();
    let full = render_to_string(&snapshot, &mut state, 140, 40);
    assert!(
        full.contains("What should we") && full.contains("build?"),
        "{full}"
    );
    assert!(full.contains("Ask anything"));
    assert!(state.is_input_focused());

    let tiny = render_to_string(&snapshot, &mut state, 24, 8);
    assert!(!tiny.is_empty());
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
fn dropdown_wraps_highlighted_details_without_selecting() {
    let mut snapshot = sample_dropdown_snapshot();
    if let Some(UiNode::Dropdown { items, .. }) = snapshot.root.as_mut() {
        let mut next = items[0].clone();
        next.id = "next".to_owned();
        next.active = false;
        next.label = "Shared prefix with a particularly long title ending in Blue".into();
        next.detail = Some(nacho_contracts::ui::DropdownItemDetail {
            identifier: Some("item-42".into()),
            description: Some("In stock".into()),
            ..Default::default()
        });
        items.push(next);
    }
    let mut state = TuiState::default();
    let _ = render_to_string(&snapshot, &mut state, 80, 20);
    let _ = handle_mouse(click(2, 0), &mut state);
    let _ = handle_key(
        press(KeyCode::Down, KeyModifiers::NONE),
        &snapshot,
        &mut state,
    );
    let rendered = render_to_string(&snapshot, &mut state, 80, 20);
    assert!(rendered.contains("ending in Blue"));
    assert!(rendered.contains("In stock"));
    assert!(!rendered.contains("item-42"));
    let first = state
        .hit_regions
        .iter()
        .find(|hit| hit.id == "dd-item:false:0")
        .expect("first row")
        .rect;
    let mut mouse = click(first.x, first.y);
    mouse.kind = MouseEventKind::Moved;
    assert!(matches!(
        handle_mouse(mouse, &mut state),
        EventOutcome::Redraw
    ));
    assert_eq!(state.open_dropdown.as_ref().expect("open").selected, 0);
    assert!(!render_to_string(&snapshot, &mut state, 80, 20).contains("In stock"));
}

#[test]
fn motion_metadata_is_inert_in_terminal_layout() {
    let snapshot: UiSnapshot = serde_json::from_value(json!({
        "root": {
            "type": "box",
            "style": {
                "key": "same",
                "layout_transition": {"duration_ms":300},
                "submit_preview": {
                    "service":"form","action_id":"save","field_id":"name","text_id":"draft",
                    "replacement":{"type":"selectable_text","id":"draft","value":"Pending"}
                }
            },
            "children":[{"type":"text","value":"Ready","tone":"default","bold":false}]
        }
    })).unwrap();
    let mut state = TuiState::default();
    let frame = render_to_string(&snapshot, &mut state, 32, 6);
    assert!(frame.contains("Ready") && !frame.contains("Pending"));
}

mod image_fallback;

#[test]
fn bounded_scroll_only_reserves_rows_for_its_content_up_to_the_limit() {
    let rows = |count| UiNode::Scroll {
        id: "bounded".to_owned(),
        style: NodeStyle {
            max_height: Some(60),
            ..NodeStyle::default()
        },
        mode: ScrollMode::Standard,
        on_near_start: None,
        on_near_end: None,
        children: vec![UiNode::Divider; count],
    };
    let state = TuiState::default();
    assert_eq!(crate::measure::flex_weight(&rows(1), Axis::Vertical), None);
    assert_eq!(crate::measure::measure_height(&rows(1), 40, &state), 1);
    assert_eq!(crate::measure::measure_height(&rows(9), 40, &state), 3);
}

#[test]
fn narrow_action_groups_wrap_at_the_spacer_and_keep_button_hits() {
    let action = |name: &str| UiNode::ActionButton {
        id: name.to_owned(),
        label: Some(name.to_owned()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::Secondary,
        service: "svc.list".to_owned(),
        plugin_id: "p.list".to_owned(),
        action_id: name.to_owned(),
        payload: json!({}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    };
    let group = UiNode::Row {
        gap: 8,
        children: vec![action("Cancel"), action("Save")],
    };
    let row = UiNode::Row {
        gap: 8,
        children: vec![action("Other options"), UiNode::Spacer, group],
    };
    let mut state = TuiState::default();
    assert_eq!(crate::measure::measure_height(&row, 24, &state), 2);
    assert_eq!(crate::measure::measure_height(&row, 80, &state), 1);
    let snapshot = UiSnapshot {
        root: Some(row),
        ..UiSnapshot::default()
    };
    let rendered = render_to_string(&snapshot, &mut state, 24, 2);
    let lines: Vec<_> = rendered.lines().collect();
    assert!(lines[0].contains("Other options"));
    assert!(lines[1].contains("Cancel") && lines[1].contains("Save"));
    let clicked = handle_mouse(click(21, 1), &mut state);
    assert!(matches!(clicked, EventOutcome::Dispatch(req) if req.action_id == "Save"));
}

#[test]
fn tiny_form_keeps_both_the_label_and_the_selected_value_visible() {
    let mut control = sample_dropdown_snapshot().root.unwrap();
    if let UiNode::Dropdown { label, .. } = &mut control {
        *label = "Long selection".to_owned();
    }
    let row = UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(8),
            ..NodeStyle::default()
        },
        children: vec![
            UiNode::Box {
                style: NodeStyle {
                    flex_grow: Some(1),
                    ..NodeStyle::default()
                },
                children: vec![UiNode::Text {
                    value: "Choose".to_owned(),
                    bold: true,
                    tone: UiTone::Default,
                }],
            },
            control,
        ],
    };
    let mut state = TuiState::default();
    assert_eq!(crate::measure::measure_height(&row, 15, &state), 2);
    assert_eq!(crate::measure::measure_height(&row, 48, &state), 1);
    let snapshot = UiSnapshot {
        root: Some(row),
        ..UiSnapshot::default()
    };
    let text = render_to_string(&snapshot, &mut state, 15, 2);
    let lines: Vec<_> = text.lines().collect();
    assert!(lines[0].contains("Choose"));
    assert!(lines[1].contains("Long selection"));
}

#[test]
fn circle_controls_have_default_glyphs_and_only_send_consumes_a_draft() {
    let action = |variant: &str| {
        serde_json::from_value::<UiNode>(json!({
            "type": "action_button", "variant": variant, "action_id": variant,
            "id": variant, "field_ids": ["draft", "other"],
        })).unwrap()
    };
    let mut state = TuiState::default();
    let send = action("circle_send");
    let stop = action("circle_stop");
    assert_eq!(crate::measure::measure_width(&send, &state), 3);
    assert_eq!(crate::measure::measure_width(&stop, &state), 3);
    let snapshot = UiSnapshot {
        root: Some(serde_json::from_value(json!({
            "type": "composer", "field_id": "draft", "action_id": "send",
            "bottom_right": [send, stop],
        })).unwrap()),
        ..Default::default()
    };
    let screen = render_to_string(&snapshot, &mut state, 32, 6);
    assert!(screen.contains(" ^ ") && screen.contains(" ■ "), "{screen}");
    assert!(!state.hit_regions.iter().any(|r| r.id == "circle_send"));
    state.ensure_input("draft", "").insert_str("hello");
    state.ensure_input("other", "retain");
    render_to_string(&snapshot, &mut state, 32, 6);
    let click_button = |state: &mut TuiState, name: &str| {
        let rect = state.hit_regions.iter().find(|r| r.id == name).unwrap().rect;
        let output = handle_mouse(click(rect.x, rect.y), state);
        assert!(matches!(output, EventOutcome::Dispatch(req) if req.payload["fields"]["draft"] == "hello"));
    };
    click_button(&mut state, "circle_stop");
    assert_eq!(state.input_text("draft"), "hello");
    click_button(&mut state, "circle_send");
    assert!(state.input_text("draft").is_empty());
    assert_eq!(state.input_text("other"), "retain");
}

#[test]
fn loading_label_fits_its_idle_width_without_an_action_target() {
    let action = serde_json::from_value::<UiNode>(json!({
        "type": "action_button", "id": "save", "label": "Save", "action_id": "save", "loading": true,
    })).unwrap();
    let mut state = TuiState::default();
    let width = crate::measure::measure_width(&action, &state);
    let snapshot = UiSnapshot { root: Some(action), ..Default::default() };
    let screen = render_to_string(&snapshot, &mut state, width, 1);
    assert!(screen.contains("Save"), "{screen}");
    assert!(state.hit_regions.is_empty());
}

#[test]
fn width_drag_previews_in_columns_and_dispatches_pixels_on_release() {
    let root = serde_json::from_value(json!({
        "type":"box","style":{"axis":"horizontal","full_height":true},"children":[
            {"type":"box","style":{"key":"panel","width":252,"border":"right","resize_width":{
                "min_px":200,"max_px":480,"min_remaining_px":400,"default_px":252,
                "on_resize":{"service":"test","action_id":"resize"}
            }}},
            {"type":"spacer"}
        ]
    }))
    .unwrap();
    let snapshot = UiSnapshot {
        root: Some(root),
        ..Default::default()
    };
    let mut state = TuiState::default();
    render_to_string(&snapshot, &mut state, 120, 10);
    assert!(matches!(
        handle_mouse(click(31, 2), &mut state),
        EventOutcome::None
    ));
    let mut event = click(39, 3);
    event.kind = MouseEventKind::Drag(MouseButton::Left);
    assert!(matches!(
        handle_mouse(event, &mut state),
        EventOutcome::Redraw
    ));
    render_to_string(&snapshot, &mut state, 120, 10);
    assert_eq!(state.hit_test(39, 2).unwrap().id, "resize:panel");
    event.kind = MouseEventKind::Up(MouseButton::Left);
    let response = handle_mouse(event, &mut state);
    assert!(matches!(response, EventOutcome::Dispatch(req)
        if req.action_id == "resize" && req.payload["width"] == 320));
    assert!(state.dragging_width.is_none());
    render_to_string(&snapshot, &mut state, 80, 10);
    assert_eq!(state.hit_test(29, 2).unwrap().id, "resize:panel");
}

#[test]
fn split_button_has_adjacent_independent_hit_targets() {
    let mut snapshot = sample_dropdown_snapshot();
    let mut menu = snapshot.root.take().unwrap();
    if let UiNode::Dropdown { variant, .. } = &mut menu {
        *variant = ButtonVariant::SplitMenu;
    }
    let mut state = TuiState::default();
    assert_eq!(crate::measure::measure_width(&menu, &state), 3);
    let primary = UiNode::ActionButton {
        id: "apply".into(),
        label: Some("Apply".into()),
        icon: None,
        tooltip: None,
        variant: ButtonVariant::SplitPrimary,
        service: "svc.m".into(),
        plugin_id: "p.m".into(),
        action_id: "apply_one".into(),
        payload: json!({}),
        field_ids: Vec::new(),
        disabled: false,
        loading: false,
    };
    snapshot.root = Some(UiNode::Box {
        style: NodeStyle {
            axis: Axis::Horizontal,
            gap: Some(0),
            ..Default::default()
        },
        children: vec![primary, menu],
    });
    let screen = render_to_string(&snapshot, &mut state, 40, 10);
    assert!(screen.contains("Apply │▾"), "{screen}");
    let main = handle_mouse(click(2, 0), &mut state);
    assert!(matches!(main, EventOutcome::Dispatch(req) if req.action_id == "apply_one"));
    let more = handle_mouse(click(8, 0), &mut state);
    assert!(matches!(more, EventOutcome::Redraw));
    assert!(state.open_dropdown.is_some());
}
