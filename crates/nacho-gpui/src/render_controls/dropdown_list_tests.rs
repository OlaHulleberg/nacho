use std::collections::HashSet;

use gpui::AssetSource as _;
use nacho_contracts::ui::{
    ButtonVariant, DropdownAction, DropdownItem, DropdownPin, MenuDivider, UiTone,
};
use serde_json::json;

use crate::assets::NachoAssets;

use super::dropdown::resolve_group_selection;
use super::dropdown_list::{
    DropdownActionClick, dropdown_action_click, dropdown_action_req, dropdown_action_spins,
    dropdown_menu_width, dropdown_on_open_req, dropdown_row_section, filter_dropdown_items,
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

fn sample_model_item(
    id: &str,
    label: &str,
    group: &str,
    subgroup: Option<&str>,
    pinned: bool,
) -> DropdownItem {
    DropdownItem {
        id: id.to_owned(),
        label: label.to_owned(),
        subtitle: None,
        icon: Some("sparkles".to_owned()),
        badge: None,
        group: Some(group.to_owned()),
        group_icon: Some("terminal".to_owned()),
        subgroup: subgroup.map(str::to_owned),
        subgroup_icon: subgroup.map(|_| "cpu".to_owned()),
        detail: None,
        divider: MenuDivider::None,
        active: false,
        disabled: false,
        tone: UiTone::Default,
        service: "service.test".to_owned(),
        plugin_id: "plugin.test".to_owned(),
        action_id: "set_model".to_owned(),
        payload: json!({ "id": id }),
        pin: Some(DropdownPin {
            pinned,
            action_id: "toggle_pin".to_owned(),
            payload: json!({ "id": id }),
        }),
    }
}

#[test]
fn group_selection_defaults_to_all_and_falls_back_to_all_when_missing() {
    let groups = vec![
        ("GroupA".to_owned(), Some("terminal".to_owned())),
        ("GroupB".to_owned(), Some("sparkles".to_owned())),
    ];
    assert_eq!(resolve_group_selection(None, &groups), None);
    assert_eq!(resolve_group_selection(Some(None), &groups), None);
    assert_eq!(
        resolve_group_selection(Some(Some("GroupA")), &groups),
        Some("GroupA".to_owned())
    );
    assert_eq!(resolve_group_selection(Some(Some("Removed")), &groups), None);
    assert!(NachoAssets.load("icons/layout-grid.svg").ok().flatten().is_some());
}

#[test]
fn filter_puts_pinned_items_first_in_all_and_group_tabs_with_pinned_section() {
    let items = [
        sample_model_item("a1", "Alpha One", "GroupA", None, false),
        sample_model_item("a2", "Alpha Two", "GroupA", None, true),
        sample_model_item("b1", "Beta One", "GroupB", None, false),
        sample_model_item("b2", "Beta Two", "GroupB", None, true),
        sample_model_item("c1", "Gamma One", "GroupC", Some("SubC"), false),
    ];
    let refs: Vec<&DropdownItem> = items.iter().collect();

    let all = filter_dropdown_items(&refs, "", None);
    let all_ids: Vec<&str> = all.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(all_ids, vec!["a2", "b2", "a1", "b1", "c1"]);
    assert_eq!(dropdown_row_section(all[0]), (Some("Pinned"), Some("star")));
    assert_eq!(dropdown_row_section(all[1]), (Some("Pinned"), Some("star")));
    assert_eq!(
        dropdown_row_section(all[2]),
        (Some("GroupA"), Some("terminal"))
    );
    assert_eq!(dropdown_row_section(all[4]), (Some("SubC"), Some("cpu")));

    let group_a = filter_dropdown_items(&refs, "", Some("GroupA"));
    let group_a_ids: Vec<&str> = group_a.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(group_a_ids, vec!["a2", "a1"]);
    assert_eq!(
        dropdown_row_section(group_a[0]),
        (Some("Pinned"), Some("star"))
    );
    assert_eq!(
        dropdown_row_section(group_a[1]),
        (Some("GroupA"), Some("terminal"))
    );

    let search = filter_dropdown_items(&refs, "beta", None);
    let search_ids: Vec<&str> = search.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(search_ids, vec!["b2", "b1"]);
}

#[test]
fn detail_cursor_tracks_identity_across_filtering_and_reordering() {
    let mut cursor = super::DropdownCursor::default();
    let mut first: DropdownItem = serde_json::from_value(json!({
        "id": "a", "label": "Shared prefix One"
    }))
    .expect("legacy item");
    let mut second: DropdownItem = serde_json::from_value(json!({
        "id": "b", "label": "Shared prefix Two"
    }))
    .expect("legacy item");
    assert!(
        serde_json::to_value(&first)
            .expect("item")
            .get("detail")
            .is_none()
    );
    assert_eq!(cursor.resolve(&[&first, &second]), None);
    first.detail = Some(Default::default());
    second.active = true;
    second.detail = Some(nacho_contracts::ui::DropdownItemDetail {
        identifier: Some("folder/item-42".into()),
        tags: vec!["Blue".into()],
        ..Default::default()
    });
    assert_eq!(cursor.resolve(&[&first, &second]), Some(1));
    assert_eq!(cursor.resolve(&[&second, &first]), Some(0));
    assert_eq!(cursor.id.as_deref(), Some("b"));
    assert_eq!(
        filter_dropdown_items(&[&first, &second], "shared 42 blue", None),
        [&second]
    );
    assert_eq!(cursor.resolve(&[&first]), Some(0));
    assert_eq!(cursor.id.as_deref(), Some("a"));
    assert_eq!(cursor.resolve(&[]), None);
    assert!(cursor.id.is_none());
}

#[test]
fn split_menu_sizes_to_its_content_independently_of_the_chevron() {
    assert_eq!(
        dropdown_menu_width(ButtonVariant::SplitMenu, false, false, false, 30.),
        None
    );
}
