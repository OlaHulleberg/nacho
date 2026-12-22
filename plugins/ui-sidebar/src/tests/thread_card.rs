use nacho_contracts::runtime::{ListRuntimesRes, RuntimeReadiness};
use nacho_contracts::ui::{Align, Axis, ButtonVariant, Justify, OverflowMode, UiNode};
use serde_json::json;

use super::{FakeHost, action, block_on, target};

#[derive(Debug, PartialEq, Eq)]
struct TopRowTrigger {
    axis: Axis,
    align: Option<Align>,
    justify: Option<Justify>,
    heading_grow: Option<u8>,
    heading_overflow: Option<OverflowMode>,
    reveal_group: Option<String>,
    trigger_width: Option<u16>,
    button_id: String,
    action_id: String,
    icon: Option<String>,
    variant: ButtonVariant,
}

fn find_clickable<'a>(node: &'a UiNode, target_id: &str) -> Option<&'a UiNode> {
    match node {
        UiNode::Clickable { id, children, .. } => {
            if id == target_id {
                return Some(node);
            }
            children
                .iter()
                .find_map(|child| find_clickable(child, target_id))
        }
        UiNode::Box { children, .. }
        | UiNode::Row { children, .. }
        | UiNode::Scroll { children, .. }
        | UiNode::Overlay { children, .. } => children
            .iter()
            .find_map(|child| find_clickable(child, target_id)),
        _ => None,
    }
}

fn thread_card_rows(host: &FakeHost, card_id: &str) -> Option<(UiNode, UiNode)> {
    let surface = block_on(crate::render::surface(host)).ok()?;
    let UiNode::Clickable { children, .. } = find_clickable(&surface.root, card_id)? else {
        return None;
    };
    if children.len() != 2 {
        return None;
    }
    Some((children[0].clone(), children[1].clone()))
}

fn extract_top_row_trigger(top_row: &UiNode) -> Option<TopRowTrigger> {
    let UiNode::Box { style, children } = top_row else {
        return None;
    };
    if children.len() != 2 {
        return None;
    }
    let UiNode::Box {
        style: heading_style,
        ..
    } = &children[0]
    else {
        return None;
    };
    let UiNode::Box {
        style: trigger_style,
        children: trigger_children,
    } = &children[1]
    else {
        return None;
    };
    let UiNode::ActionButton {
        id,
        action_id,
        icon,
        variant,
        ..
    } = trigger_children.last()?
    else {
        return None;
    };
    Some(TopRowTrigger {
        axis: style.axis,
        align: style.align,
        justify: style.justify,
        heading_grow: heading_style.flex_grow,
        heading_overflow: heading_style.overflow,
        reveal_group: trigger_style.reveal_on_hover_group.clone(),
        trigger_width: trigger_style.width,
        button_id: id.clone(),
        action_id: action_id.clone(),
        icon: icon.clone(),
        variant: *variant,
    })
}

fn expected_trigger(
    reveal_group: &str,
    button_id: &str,
    action_id: &str,
    icon: &str,
) -> TopRowTrigger {
    TopRowTrigger {
        axis: Axis::Horizontal,
        align: Some(Align::Center),
        justify: Some(Justify::Between),
        heading_grow: Some(1),
        heading_overflow: Some(OverflowMode::Hidden),
        reveal_group: Some(reveal_group.to_owned()),
        trigger_width: Some(if action_id == "archive_session" {
            44
        } else {
            22
        }),
        button_id: button_id.to_owned(),
        action_id: action_id.to_owned(),
        icon: Some(icon.to_owned()),
        variant: ButtonVariant::CompactIcon,
    }
}

#[test]
fn archive_button_lives_in_top_row_alongside_title_not_bottom_row() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_runtimes(ListRuntimesRes {
        runtimes: vec![
            target("local", "This machine", "laptop", RuntimeReadiness::Ready),
            target("remote", "Cloud", "cloud", RuntimeReadiness::Ready),
        ],
        default_runtime_id: "local".to_owned(),
    });
    host.seed_session(
        "sess-1",
        "Implement multi-runtime orchestration pipeline",
        None,
    );
    host.seed_subagent("sub-1", "@review · Smoke test", "sess-1");
    host.seed_project_assignment("sess-1", "nacho");
    host.seed_assignment("sess-1", "remote");
    host.mark_running("sess-1");
    host.mark_running("sub-1");
    host.select("sess-1");

    let (top_row, bottom_row) = thread_card_rows(&host, "thread-sess-1").expect("thread card rows");
    assert_eq!(
        extract_top_row_trigger(&top_row),
        Some(expected_trigger(
            "thread-row-sess-1",
            "thread-archive-sess-1",
            "archive_session",
            "archive",
        ))
    );

    let top_json = serde_json::to_value(&top_row)
        .expect("top json")
        .to_string();
    assert!(top_json.contains("Implement multi-runtime") && top_json.contains('…'));

    let bottom_json = serde_json::to_value(&bottom_row)
        .expect("bottom json")
        .to_string();
    assert!(bottom_json.contains("nacho · Cloud"));
    assert!(bottom_json.contains("Working"));
    assert!(bottom_json.contains("+1"));
    assert!(!bottom_json.contains("thread-archive-sess-1"));
    assert!(!bottom_json.contains("archive_session"));
}

#[test]
fn archived_thread_restore_button_lives_in_top_row_not_bottom_row() {
    let host = FakeHost::default();
    host.seed_project("main");
    host.seed_session("sess-arch", "Archived thread", None);
    host.seed_project_assignment("sess-arch", "nacho");
    assert!(
        action(
            &host,
            "archive_session",
            json!({ "session_id": "sess-arch" })
        )
        .ok
    );
    assert!(action(&host, "toggle_archived", json!({})).ok);

    let (top_row, bottom_row) =
        thread_card_rows(&host, "thread-sess-arch").expect("archived thread card rows");
    assert_eq!(
        extract_top_row_trigger(&top_row),
        Some(expected_trigger(
            "thread-row-sess-arch",
            "thread-restore-sess-arch",
            "unarchive_session",
            "rotate-ccw",
        ))
    );

    let UiNode::Box {
        children: bottom_children,
        ..
    } = &bottom_row
    else {
        panic!("expected bottom row box");
    };
    assert_eq!(bottom_children.len(), 1);
    let bottom_json = serde_json::to_value(&bottom_row)
        .expect("bottom json")
        .to_string();
    assert!(bottom_json.contains("nacho · This machine"));
    assert!(!bottom_json.contains("thread-restore-sess-arch"));
    assert!(!bottom_json.contains("unarchive_session"));
}

#[test]
fn regenerate_menu_tracks_active_services_and_dispatches_the_clicked_thread() {
    use nacho_contracts::services;

    let mut host = FakeHost::default();
    host.seed_session("s", "Seed", None);
    host.seed_session("other", "Other", None);
    host.select("other");
    assert!(!super::render(&host).contains("Regenerate title"));
    host.kernel_status = Some(json!({"active_services":[services::SESSION]}));
    assert!(!super::render(&host).contains("Regenerate title"));
    host.kernel_status =
        Some(json!({"active_services":[services::SESSION, services::THREAD_TITLES]}));
    let surface = block_on(crate::render::surface(&host)).expect("surface");
    let UiNode::Clickable { context_menu, .. } =
        find_clickable(&surface.root, "thread-s").expect("thread")
    else {
        panic!("expected thread menu");
    };
    let item = context_menu
        .iter()
        .find(|item| item.label == "Regenerate title")
        .expect("regenerate");
    assert_eq!(item.service, super::SERVICE);
    let response = action(&host, &item.action_id, item.payload.clone());
    assert!(response.ok);
    assert_eq!(
        *host.regenerated.lock().expect("calls"),
        [json!({"session_id":"s"})]
    );
    host.kernel_status = Some(json!({
        "active_services":[],
        "plugins":[{"state":"Disabled","provides":[services::THREAD_TITLES]}]
    }));
    assert!(!super::render(&host).contains("Regenerate title"));
    let stale = action(&host, &item.action_id, item.payload.clone());
    assert!(!stale.ok);
    assert!(stale.message.is_some());
    assert_eq!(host.regenerated.lock().expect("calls").len(), 1);
}

#[test]
fn only_the_selected_title_glyphs_receive_the_inverse_tint() {
    use nacho_contracts::{
        services,
        ui::{TextMotionKind, UiTone},
    };
    let host = FakeHost {
        kernel_status: Some(json!({"active_services":[services::THREAD_TITLES]})),
        activity: json!({"sessions":{"one":{
            "token":"abc","phase":"generating","original_title":"First","expires_at_ms":9999999999999_u64
        }}}),
        ..Default::default()
    };
    host.seed_session("one", "First", None);
    host.select("one");
    let (top, bottom) = thread_card_rows(&host, "thread-one").unwrap();
    let UiNode::Box { children, .. } = &top else {
        panic!()
    };
    let UiNode::Box {
        children: heading, ..
    } = &children[0]
    else {
        panic!()
    };
    let UiNode::Box {
        style,
        children: label,
    } = &heading[0]
    else {
        panic!()
    };
    assert_eq!(style.key.as_deref(), Some("sidebar-title-one"));
    assert!(matches!(
        label.as_slice(),
        [UiNode::RichText { truncate: true, .. }]
    ));
    let motion = style.text_motion.as_ref().unwrap();
    assert_eq!(motion.token, "abc");
    assert_eq!(motion.tint, UiTone::Accent);
    assert_eq!(motion.effect, TextMotionKind::TintPulse);
    assert_eq!((motion.delay_ms, motion.duration_ms), (120, 1800));
    assert!(
        !json!([children[1], bottom])
            .to_string()
            .contains("text_motion")
    );
}
