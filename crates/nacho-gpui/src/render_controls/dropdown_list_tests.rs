use std::collections::HashSet;

use nacho_contracts::ui::{ButtonVariant, DropdownAction};
use serde_json::json;

use super::dropdown_list::{
    DropdownActionClick, dropdown_action_click, dropdown_action_req, dropdown_action_spins,
    dropdown_menu_width, dropdown_on_open_req,
};

fn sample_action(keep_open: bool, spin_while_pending: bool) -> DropdownAction {
    DropdownAction {
        id: "dd-refresh".to_owned(),
        icon: "refresh-cw".to_owned(),
        tooltip: "Refresh".to_owned(),
        spin_while_pending,
        keep_open,
        service: "service.test".to_owned(),
        plugin_id: "plugin.test".to_owned(),
        action_id: "refresh".to_owned(),
        payload: json!({ "target": "alpha" }),
    }
}

#[test]
fn plain_secondary_menu_matches_trigger_width() {
    assert_eq!(
        dropdown_menu_width(ButtonVariant::Secondary, false, false, false, 408.),
        Some(408.)
    );
}

#[test]
fn plain_secondary_menu_keeps_floor_for_narrow_or_unmeasured_trigger() {
    assert_eq!(
        dropdown_menu_width(ButtonVariant::Secondary, false, false, false, 120.),
        Some(232.)
    );
    assert_eq!(
        dropdown_menu_width(ButtonVariant::Secondary, false, false, false, 0.),
        Some(232.)
    );
}

#[test]
fn plain_ghost_menu_stays_content_sized() {
    assert_eq!(
        dropdown_menu_width(ButtonVariant::Ghost, false, false, false, 408.),
        None
    );
}

#[test]
fn rail_search_and_side_widths_ignore_trigger_width() {
    let secondary = ButtonVariant::Secondary;
    assert_eq!(
        dropdown_menu_width(secondary, true, true, false, 600.),
        Some(460.)
    );
    assert_eq!(
        dropdown_menu_width(secondary, true, false, false, 600.),
        Some(440.)
    );
    assert_eq!(
        dropdown_menu_width(secondary, false, false, true, 600.),
        Some(500.)
    );
    assert_eq!(
        dropdown_menu_width(secondary, true, true, true, 600.),
        Some(680.)
    );
}

#[test]
fn keep_open_header_action_tracks_pending_state_and_spins() {
    let refresh = sample_action(true, true);
    let mut pending_actions = HashSet::new();

    assert!(!dropdown_action_spins(&refresh, pending_actions.contains(&refresh.id)));
    assert_eq!(
        dropdown_action_click(&refresh, pending_actions.contains(&refresh.id)),
        DropdownActionClick::Dispatch { close_menu: false }
    );

    let req = dropdown_action_req(&refresh);
    assert_eq!(req.surface_id, "dd-refresh");
    assert_eq!(req.service, "service.test");
    assert_eq!(req.action_id, "refresh");
    assert_eq!(req.payload["target"], "alpha");

    pending_actions.insert(req.surface_id);
    assert!(dropdown_action_spins(&refresh, pending_actions.contains(&refresh.id)));
    assert_eq!(
        dropdown_action_click(&refresh, pending_actions.contains(&refresh.id)),
        DropdownActionClick::IgnorePending
    );
}

#[test]
fn non_keep_open_rail_action_closes_menu_and_never_spins() {
    let configure = sample_action(false, false);
    assert_eq!(
        dropdown_action_click(&configure, false),
        DropdownActionClick::Dispatch { close_menu: true }
    );
    assert!(!dropdown_action_spins(&configure, true));
}

#[test]
fn on_open_action_dispatches_once_and_skips_while_pending() {
    let sync = sample_action(true, false);
    let mut pending = HashSet::new();

    let req = dropdown_on_open_req(Some(&sync), &pending).expect("dispatch on open");
    assert_eq!(req.surface_id, "dd-refresh");
    assert_eq!(req.action_id, "refresh");

    pending.insert(req.surface_id);
    assert!(dropdown_on_open_req(Some(&sync), &pending).is_none());
    assert!(dropdown_on_open_req(None, &pending).is_none());
}
