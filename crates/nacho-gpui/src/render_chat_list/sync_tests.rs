use gpui::{ListOffset, px};

use super::*;

fn message(id: &str, content: &str) -> UiNode {
    UiNode::Markdown {
        id: id.to_owned(),
        content: content.to_owned(),
        stream_smooth: false,
    }
}

fn list_of(mode: ScrollMode, nodes: Vec<UiNode>) -> VirtualListData {
    build_virtual_list_data(&NodeStyle::default(), mode, &nodes)
}

fn messages(mode: ScrollMode, range: Range<usize>) -> VirtualListData {
    let nodes = range.map(|n| message(&format!("m{n}"), "hello")).collect();
    list_of(mode, nodes)
}

fn with_edit(data: &VirtualListData, ix: usize) -> VirtualListData {
    let mut nodes: Vec<UiNode> = data.rows.iter().map(|row| row.node.clone()).collect();
    nodes[ix] = message(&format!("m{ix}"), "edited");
    list_of(data.metrics.mode, nodes)
}

fn state_for(data: &VirtualListData) -> ListState {
    let state = new_list_state(data.metrics.mode);
    state.reset(data.rows.len());
    if data.metrics.mode == ScrollMode::VirtualizedTail {
        state.scroll_to_end();
    }
    state
}

fn scrolled_up(state: &ListState, item_ix: usize) -> ListOffset {
    let offset = ListOffset {
        item_ix,
        offset_in_item: px(12.),
    };
    state.scroll_to(offset);
    offset
}

#[test]
fn a_changed_first_row_is_remeasured_and_keeps_a_scrolled_up_reader() {
    let prev = messages(ScrollMode::VirtualizedTail, 0..6);
    let next = with_edit(&prev, 0);
    let state = state_for(&prev);
    let offset = scrolled_up(&state, 3);
    assert_eq!(
        diff_rows(&prev.rows, &next.rows).map(|diff| diff.remeasured),
        Some(0..1)
    );
    let outcome = sync_single_list_state(&prev, &next, &state);
    assert_eq!(outcome, VirtualSyncOutcome::Updated);
    assert_eq!(state.logical_scroll_top(), offset);
    assert_eq!(state.item_count(), 6);
}

#[test]
fn a_changed_middle_row_remeasures_only_that_row() {
    let prev = messages(ScrollMode::VirtualizedTail, 0..6);
    let next = with_edit(&prev, 2);
    let diff = diff_rows(&prev.rows, &next.rows);
    let expected = RowDiff {
        dropped_front: 0,
        added_front: 0,
        remeasured: 2..3,
        spliced: 3..3,
        inserted: 0,
    };
    assert_eq!(diff, Some(expected));
}

#[test]
fn a_dropped_prefix_keeps_the_reader_on_the_same_row() {
    let prev = messages(ScrollMode::VirtualizedTail, 0..10);
    let next = messages(ScrollMode::VirtualizedTail, 3..11);
    let state = state_for(&prev);
    scrolled_up(&state, 6);
    let diff = diff_rows(&prev.rows, &next.rows);
    assert_eq!(diff.as_ref().map(|diff| diff.dropped_front), Some(3));
    assert_eq!(
        diff.as_ref().map(|diff| diff.remeasured.clone()),
        Some(0..1)
    );
    let outcome = sync_single_list_state(&prev, &next, &state);
    assert_eq!(outcome, VirtualSyncOutcome::Updated);
    assert_eq!(state.logical_scroll_top().item_ix, 3);
    assert_eq!(state.item_count(), 8);
}

#[test]
fn rows_added_in_front_keep_the_reader_on_the_same_row() {
    let prev = messages(ScrollMode::VirtualizedTail, 5..10);
    let next = messages(ScrollMode::VirtualizedTail, 0..10);
    let state = state_for(&prev);
    scrolled_up(&state, 2);
    assert_eq!(
        sync_single_list_state(&prev, &next, &state),
        VirtualSyncOutcome::Updated
    );
    assert_eq!(state.logical_scroll_top().item_ix, 7);
    assert_eq!(state.item_count(), 10);
}

#[test]
fn a_list_following_the_tail_still_follows_appended_rows() {
    let prev = messages(ScrollMode::VirtualizedTail, 0..4);
    let next = with_edit(&messages(ScrollMode::VirtualizedTail, 0..6), 0);
    let state = state_for(&prev);
    assert!(state.is_following_tail());
    assert_eq!(
        sync_single_list_state(&prev, &next, &state),
        VirtualSyncOutcome::Updated
    );
    assert_eq!(state.item_count(), 6);
    assert_eq!(state.logical_scroll_top().item_ix, 6);
}

#[test]
fn a_list_sharing_no_rows_still_resets_to_the_end() {
    let prev = messages(ScrollMode::VirtualizedTail, 0..4);
    let next = messages(ScrollMode::VirtualizedTail, 10..13);
    let state = state_for(&prev);
    scrolled_up(&state, 1);
    assert_eq!(
        sync_single_list_state(&prev, &next, &state),
        VirtualSyncOutcome::Reset
    );
    assert_eq!(state.logical_scroll_top().item_ix, 3);
}

#[test]
fn identical_rows_are_unchanged() {
    let prev = messages(ScrollMode::VirtualizedTop, 0..3);
    let state = state_for(&prev);
    assert_eq!(
        sync_single_list_state(&prev, &prev.clone(), &state),
        VirtualSyncOutcome::Unchanged
    );
}

fn animated(key: &str, label: &str) -> UiNode {
    use nacho_contracts::ui::{AnimationEasing, AnimationKind, AnimationSpec};
    UiNode::Box {
        style: NodeStyle {
            key: Some(key.to_owned()),
            animation: Some(AnimationSpec {
                kind: AnimationKind::SlideUp,
                duration_ms: 1000,
                easing: AnimationEasing::EaseOut,
                repeat: false,
                live: false,
            }),
            ..Default::default()
        },
        children: vec![message(label, label)],
    }
}

fn scoped(key: &str, rows: Vec<UiNode>) -> VirtualListData {
    let mut data = list_of(ScrollMode::VirtualizedTail, rows);
    data.key = Some(key.to_owned());
    data
}

#[test]
fn a_preview_acquires_a_list_key_and_keeps_its_entrance_on_acknowledgement() {
    let preview = list_of(
        ScrollMode::VirtualizedTail,
        vec![animated("first", "draft")],
    );
    let entry = VirtualScrollEntry::new(preview, true);
    let start = entry.arrivals[&0];
    let mounted = entry.mounted;
    let mut entries = HashMap::from([("list".to_owned(), entry)]);
    let next = scoped(
        "a",
        vec![animated("first", "confirmed"), animated("second", "new")],
    );
    let outcome = sync_virtual_scrolls(&mut entries, HashMap::from([("list".to_owned(), next)]));
    let entry = &entries["list"];
    assert_eq!(outcome, VirtualSyncOutcome::Updated);
    assert!(mounted.is_some());
    assert_eq!(entry.mounted, mounted);
    assert_eq!(entry.arrivals[&0], start);
    assert_eq!(entry.arrivals.len(), 2);
    assert_eq!(entry.state.item_count(), 2);
    assert!(entry.state.is_following_tail());
}

#[test]
fn appends_animate_but_history_paging_edits_and_scope_changes_do_not_replay() {
    let initial = scoped("a", vec![animated("1", "one")]);
    let mut entries = HashMap::new();
    let replace = |entries: &mut _, data| {
        sync_virtual_scrolls(entries, HashMap::from([("list".to_owned(), data)]))
    };
    replace(&mut entries, initial);
    assert!(entries["list"].arrivals.is_empty());
    let rows = vec![animated("1", "one"), animated("2", "two")];
    replace(&mut entries, scoped("a", rows));
    let start = entries["list"].arrivals[&1];
    let next = vec![
        animated("0", "zero"),
        animated("1", "one"),
        animated("2", "more"),
    ];
    replace(&mut entries, scoped("a", next.clone()));
    assert_eq!(*entries["list"].arrivals, HashMap::from([(2, start)]));
    assert_eq!(
        replace(&mut entries, scoped("b", next)),
        VirtualSyncOutcome::Reset
    );
    let entry = &entries["list"];
    assert!(entry.arrivals.is_empty() && entry.mounted.is_none());
}

#[test]
fn an_expired_entrance_is_not_renewed_when_its_content_changes() {
    let old = scoped("a", vec![animated("item", "old")]);
    let next = scoped("a", vec![animated("item", "new")]);
    let start = Instant::now() - std::time::Duration::from_secs(2);
    assert!(arrivals(&old.rows, &next.rows, &HashMap::from([(0, start)])).is_empty());
}
