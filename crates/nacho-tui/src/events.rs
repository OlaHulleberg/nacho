use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use nacho_contracts::ui::{
    Axis, ComposerBinding, DropdownAction, DropdownItem, ScrollMode, UiActionReq, UiActionTarget,
    UiSnapshot,
};

use crate::keybindings;
use crate::state::{
    ActionSpec, DragSplitState, DropdownPopupSpec, DropdownPopupState, HitAction, TuiState,
};

#[derive(Debug, Clone)]
pub enum EventOutcome {
    None,
    Redraw,
    Dispatch(UiActionReq),
    Quit,
}

pub fn handle_key(key: KeyEvent, snapshot: &UiSnapshot, state: &mut TuiState) -> EventOutcome {
    if key.kind != KeyEventKind::Press {
        return EventOutcome::None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('q')) {
        state.quit_requested = true;
        return EventOutcome::Quit;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
        return handle_ctrl_c(state);
    }
    if state.open_dropdown.is_some() {
        return handle_dropdown_key(key, state);
    }
    if state.has_overlay && key.code == KeyCode::Esc {
        return dismiss_top_overlay(state);
    }
    if let Some(binding) =
        keybindings::match_keybinding(&snapshot.keybindings, key, state.is_input_focused())
    {
        return EventOutcome::Dispatch(UiActionReq {
            surface_id: binding.id.clone(),
            plugin_id: binding.plugin_id.clone(),
            service: binding.service.clone(),
            action_id: binding.action_id.clone(),
            payload: binding.payload.clone(),
        });
    }
    handle_navigation_or_focus_key(key, state)
}

fn handle_ctrl_c(state: &mut TuiState) -> EventOutcome {
    if let Some(HitAction::FocusInput { field_id, .. }) =
        state.focused_region().map(|r| r.action.clone())
        && state.inputs.get(&field_id).is_some_and(|b| !b.is_empty())
    {
        if let Some(buf) = state.inputs.get_mut(&field_id) {
            buf.clear();
        }
        return input_changed(state, &field_id);
    }
    state.quit_requested = true;
    EventOutcome::Quit
}

fn handle_navigation_or_focus_key(key: KeyEvent, state: &mut TuiState) -> EventOutcome {
    if key.code == KeyCode::Tab
        && key.modifiers.is_empty()
        && let Some(HitAction::FocusInput {
            field_id,
            bindings,
            multiline,
            ..
        }) = state.focused_region().map(|region| region.action.clone())
        && let Some(binding) = bindings
            .iter()
            .find(|binding| binding.chord.eq_ignore_ascii_case("Tab"))
        && !state.input_text(&field_id).trim().is_empty()
    {
        let spec = binding_spec(&field_id, binding);
        return dispatch_spec(state, &spec, multiline);
    }
    match key.code {
        KeyCode::Tab => {
            state.cycle_focus(false);
            return EventOutcome::Redraw;
        }
        KeyCode::BackTab => {
            state.cycle_focus(true);
            return EventOutcome::Redraw;
        }
        KeyCode::PageUp => return scroll_primary(state, -8),
        KeyCode::PageDown => return scroll_primary(state, 8),
        _ => {}
    }
    let Some(region) = state.focused_region().cloned() else {
        return EventOutcome::None;
    };
    match region.action {
        HitAction::FocusInput {
            field_id,
            submit,
            bindings,
            multiline,
        } => handle_input_key(
            key,
            state,
            &field_id,
            InputActions {
                submit,
                bindings: &bindings,
                multiline,
            },
        ),
        action => handle_control_key(key, state, action),
    }
}

struct InputActions<'a> {
    submit: Option<ActionSpec>,
    bindings: &'a [ComposerBinding],
    multiline: bool,
}

fn handle_input_key(
    key: KeyEvent,
    state: &mut TuiState,
    field_id: &str,
    actions: InputActions<'_>,
) -> EventOutcome {
    let mods = key.modifiers;
    let InputActions {
        submit,
        bindings,
        multiline,
    } = actions;
    if key.code == KeyCode::Enter {
        if multiline && (submit.is_none() || mods.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT)) {
            state.inputs.entry(field_id.into()).or_default().insert_char('\n');
            return EventOutcome::Redraw;
        }
        if !mods.contains(KeyModifiers::CONTROL)
            && !mods.contains(KeyModifiers::ALT)
            && let Some(binding) = bindings
                .iter()
                .find(|binding| binding.chord.eq_ignore_ascii_case("Enter"))
        {
            let spec = binding_spec(field_id, binding);
            return dispatch_spec(state, &spec, multiline);
        }
        if let Some(spec) = submit {
            return dispatch_spec(state, &spec, multiline);
        }
        return EventOutcome::None;
    }
    let live = state.change_actions.contains_key(field_id);
    let buf = state.inputs.entry(field_id.into()).or_default();
    let previous = live.then(|| buf.text().to_owned());
    match key.code {
        KeyCode::Backspace => buf.backspace(),
        KeyCode::Delete => buf.delete(),
        KeyCode::Up | KeyCode::Down if multiline => buf.move_line(key.code == KeyCode::Down),
        KeyCode::Left => buf.move_left(),
        KeyCode::Right => buf.move_right(),
        KeyCode::Home => buf.move_home(),
        KeyCode::End => buf.move_end(),
        KeyCode::Char('a') if mods.contains(KeyModifiers::CONTROL) => buf.move_home(),
        KeyCode::Char('e') if mods.contains(KeyModifiers::CONTROL) => buf.move_end(),
        KeyCode::Char('u') if mods.contains(KeyModifiers::CONTROL) => buf.clear_to_start(),
        KeyCode::Char('w') if mods.contains(KeyModifiers::CONTROL) => buf.delete_word_back(),
        KeyCode::Char(ch) if !mods.contains(KeyModifiers::CONTROL) && !mods.contains(KeyModifiers::ALT) => {
            buf.insert_char(ch);
        }
        _ => return EventOutcome::None,
    }
    if previous.as_deref().is_some_and(|old| old != buf.text()) {
        return input_changed(state, field_id);
    }
    EventOutcome::Redraw
}

fn input_changed(state: &mut TuiState, field_id: &str) -> EventOutcome {
    let Some(spec) = state.change_actions.get(field_id) else {
        return EventOutcome::Redraw;
    };
    let mut request = spec.into_request(state.collect_fields(&spec.field_ids));
    request.payload["value"] = request.payload["fields"][field_id].clone();
    EventOutcome::Dispatch(request)
}

fn handle_control_key(key: KeyEvent, state: &mut TuiState, action: HitAction) -> EventOutcome {
    match key.code {
        KeyCode::Enter | KeyCode::Char(' ') => activate_hit(state, action),
        KeyCode::Up => scroll_primary(state, -3),
        KeyCode::Down => scroll_primary(state, 3),
        _ => EventOutcome::None,
    }
}

pub fn handle_paste(text: &str, state: &mut TuiState) -> EventOutcome {
    let Some(HitAction::FocusInput {
        field_id,
        multiline,
        ..
    }) = state.focused_region().map(|r| r.action.clone())
    else {
        return EventOutcome::None;
    };
    let clean = if multiline {
        text.replace("\r\n", "\n")
    } else {
        text.replace(['\r', '\n'], " ")
    };
    state.inputs.entry(field_id.clone()).or_default().insert_str(&clean);
    input_changed(state, &field_id)
}

pub fn handle_mouse(mouse: MouseEvent, state: &mut TuiState) -> EventOutcome {
    match mouse.kind {
        MouseEventKind::Moved if state.open_dropdown.is_some() => {
            hover_dropdown(mouse.column, mouse.row, state)
        }
        MouseEventKind::Down(MouseButton::Left) => handle_left_click(mouse.column, mouse.row, state),
        MouseEventKind::Drag(MouseButton::Left) if state.dragging_width.is_some() => {
            resize_width(state, mouse.column, false)
        }
        MouseEventKind::Drag(MouseButton::Left) => handle_split_drag(mouse.column, mouse.row, state),
        MouseEventKind::Up(MouseButton::Left) => {
            state.dragging_split = None;
            resize_width(state, mouse.column, true)
        }
        MouseEventKind::ScrollUp => scroll_at_point(state, mouse.column, mouse.row, -3),
        MouseEventKind::ScrollDown => scroll_at_point(state, mouse.column, mouse.row, 3),
        _ => EventOutcome::None,
    }
}

fn hover_dropdown(col: u16, row: u16, state: &mut TuiState) -> EventOutcome {
    let Some(HitAction::SelectDropdownItem {
        in_side_panel: false,
        index,
    }) = state.hit_test(col, row).map(|region| &region.action)
    else {
        return EventOutcome::None;
    };
    let index = *index;
    if let Some(popup) = &mut state.open_dropdown
        && (popup.side_focused || popup.selected != index)
        && popup.spec.items.iter().any(|item| item.detail.is_some())
    {
        popup.side_focused = false;
        popup.selected = index;
        return EventOutcome::Redraw;
    }
    EventOutcome::None
}

fn handle_left_click(col: u16, row: u16, state: &mut TuiState) -> EventOutcome {
    let Some(region) = state.hit_test(col, row).cloned() else {
        if state.open_dropdown.is_some() {
            state.open_dropdown = None;
            return EventOutcome::Redraw;
        }
        return EventOutcome::None;
    };
    if region.focusable {
        state.focused_id = Some(region.id);
    }
    activate_hit(state, region.action)
}

fn activate_hit(state: &mut TuiState, action: HitAction) -> EventOutcome {
    match action {
        HitAction::Dispatch(spec) => {
            state.open_dropdown = None;
            dispatch_spec(state, &spec, false)
        }
        HitAction::Submit(spec) => {
            state.open_dropdown = None;
            dispatch_spec(state, &spec, true)
        }
        HitAction::FocusInput { .. } => {
            state.open_dropdown = None;
            EventOutcome::Redraw
        }
        HitAction::ToggleCollapsible(id) => {
            state.open_dropdown = None;
            state.toggle_collapsible(&id, false);
            EventOutcome::Redraw
        }
        HitAction::OpenDropdown(spec) => toggle_dropdown(state, *spec),
        HitAction::SelectDropdownItem {
            in_side_panel,
            index,
        } => select_dropdown_item(state, in_side_panel, index),
        HitAction::TriggerDropdownAction(action) => trigger_dropdown_action(state, *action),
        HitAction::CloseDropdown => {
            state.open_dropdown = None;
            EventOutcome::Redraw
        }
        HitAction::DismissOverlay(id, target) => dismiss(id, target),
        HitAction::DragWidth(drag) => {
            state.dragging_width = Some(drag);
            EventOutcome::None
        }
        HitAction::DragSplit { id, axis, area } => {
            state.dragging_split = Some(DragSplitState { id, axis, area });
            EventOutcome::None
        }
    }
}

fn toggle_dropdown(state: &mut TuiState, spec: DropdownPopupSpec) -> EventOutcome {
    if state
        .open_dropdown
        .as_ref()
        .is_some_and(|open| open.spec.id == spec.id)
    {
        state.open_dropdown = None;
        return EventOutcome::Redraw;
    }
    let selected = spec
        .items
        .iter()
        .position(|item| item.active && !item.disabled)
        .or_else(|| spec.items.iter().position(|item| !item.disabled))
        .unwrap_or(0);
    let side_selected = spec
        .side_panel
        .as_ref()
        .and_then(|panel| panel.items.iter().position(|item| item.active && !item.disabled))
        .unwrap_or(0);
    let on_open = spec.on_open_action.clone();
    state.open_dropdown = Some(DropdownPopupState {
        spec,
        selected,
        side_selected,
        side_focused: false,
    });
    if let Some(action) = on_open {
        return EventOutcome::Dispatch(UiActionReq {
            surface_id: action.id,
            plugin_id: action.plugin_id,
            service: action.service,
            action_id: action.action_id,
            payload: action.payload,
        });
    }
    EventOutcome::Redraw
}

fn handle_dropdown_key(key: KeyEvent, state: &mut TuiState) -> EventOutcome {
    let Some(popup) = state.open_dropdown.as_mut() else {
        return EventOutcome::None;
    };
    match key.code {
        KeyCode::Esc => {
            state.open_dropdown = None;
            EventOutcome::Redraw
        }
        KeyCode::Left if popup.side_focused => {
            popup.side_focused = false;
            EventOutcome::Redraw
        }
        KeyCode::Right if !popup.side_focused && popup.spec.side_panel.is_some() => {
            popup.side_focused = true;
            EventOutcome::Redraw
        }
        KeyCode::Up | KeyCode::Char('k') => {
            step_dropdown_selection(popup, -1);
            EventOutcome::Redraw
        }
        KeyCode::Down | KeyCode::Char('j') => {
            step_dropdown_selection(popup, 1);
            EventOutcome::Redraw
        }
        KeyCode::Char('r') if popup.spec.header_action.is_some() => {
            if let Some(action) = popup.spec.header_action.clone() {
                trigger_dropdown_action(state, action)
            } else {
                EventOutcome::None
            }
        }
        KeyCode::Enter | KeyCode::Char(' ') => {
            let in_side = popup.side_focused;
            let idx = if in_side {
                popup.side_selected
            } else {
                popup.selected
            };
            select_dropdown_item(state, in_side, idx)
        }
        _ => EventOutcome::None,
    }
}

fn step_dropdown_selection(popup: &mut DropdownPopupState, delta: i32) {
    let items: &[DropdownItem] = if popup.side_focused {
        popup
            .spec
            .side_panel
            .as_ref()
            .map_or(&[], |panel| panel.items.as_slice())
    } else {
        &popup.spec.items
    };
    let len = items.len();
    if len == 0 {
        return;
    }
    let current = if popup.side_focused {
        &mut popup.side_selected
    } else {
        &mut popup.selected
    };
    for _ in 0..len {
        *current = if delta < 0 {
            if *current == 0 { len - 1 } else { *current - 1 }
        } else {
            (*current + 1) % len
        };
        if !items[*current].disabled {
            break;
        }
    }
}

fn select_dropdown_item(state: &mut TuiState, in_side_panel: bool, index: usize) -> EventOutcome {
    let Some(popup) = state.open_dropdown.take() else {
        return EventOutcome::None;
    };
    let item = if in_side_panel {
        popup
            .spec
            .side_panel
            .as_ref()
            .and_then(|panel| panel.items.get(index))
            .cloned()
    } else {
        popup.spec.items.get(index).cloned()
    };
    let Some(item) = item.filter(|entry| !entry.disabled) else {
        return EventOutcome::Redraw;
    };
    EventOutcome::Dispatch(UiActionReq {
        surface_id: item.id,
        plugin_id: item.plugin_id,
        service: item.service,
        action_id: item.action_id,
        payload: item.payload,
    })
}

fn trigger_dropdown_action(state: &mut TuiState, action: DropdownAction) -> EventOutcome {
    if !action.keep_open {
        state.open_dropdown = None;
    }
    EventOutcome::Dispatch(UiActionReq {
        surface_id: action.id,
        plugin_id: action.plugin_id,
        service: action.service,
        action_id: action.action_id,
        payload: action.payload,
    })
}

fn resize_width(state: &mut TuiState, column: u16, release: bool) -> EventOutcome {
    let Some(mut drag) = state.dragging_width.take() else {
        return EventOutcome::None;
    };
    let (min, max) = drag.limits;
    drag.width = column
        .saturating_sub(drag.x)
        .saturating_add(1)
        .clamp(min, max);
    if !release {
        state.dragging_width = Some(drag);
        return EventOutcome::Redraw;
    }
    if drag.width == drag.start {
        return EventOutcome::Redraw;
    }
    state.pending_width = Some((drag.id, drag.width));
    let mut payload = drag.target.payload.as_object().cloned().unwrap_or_default();
    payload.insert("width".into(), drag.width.saturating_mul(8).into());
    drag.target.payload = payload.into();
    dispatch_target(drag.target)
}

fn handle_split_drag(col: u16, row: u16, state: &mut TuiState) -> EventOutcome {
    let Some(drag) = state.dragging_split.clone() else {
        return EventOutcome::None;
    };
    let pct = match drag.axis {
        Axis::Horizontal if drag.area.width > 0 => {
            let rel = col.saturating_sub(drag.area.x);
            ((u32::from(rel) * 100) / u32::from(drag.area.width)).clamp(15, 85) as u16
        }
        Axis::Vertical if drag.area.height > 0 => {
            let rel = row.saturating_sub(drag.area.y);
            ((u32::from(rel) * 100) / u32::from(drag.area.height)).clamp(15, 85) as u16
        }
        _ => return EventOutcome::None,
    };
    state.split_ratios.insert(drag.id, pct);
    EventOutcome::Redraw
}

fn scroll_at_point(state: &mut TuiState, col: u16, row: u16, delta: i32) -> EventOutcome {
    let target = state
        .scroll_at(col, row)
        .cloned()
        .or_else(|| primary_scroll(state));
    let Some(region) = target else {
        return EventOutcome::None;
    };
    apply_scroll(state, &region, delta)
}

fn scroll_primary(state: &mut TuiState, delta: i32) -> EventOutcome {
    let Some(region) = primary_scroll(state) else {
        return EventOutcome::None;
    };
    apply_scroll(state, &region, delta)
}

fn primary_scroll(state: &TuiState) -> Option<crate::state::ScrollRegion> {
    state
        .scroll_regions
        .iter()
        .max_by_key(|region| u32::from(region.rect.width) * u32::from(region.rect.height))
        .cloned()
}

fn apply_scroll(
    state: &mut TuiState,
    region: &crate::state::ScrollRegion,
    delta: i32,
) -> EventOutcome {
    let entry = state.scrolls.entry(region.id.clone()).or_default();
    let before = entry.offset;
    entry.scroll_by(delta, region.mode);
    let after = entry.offset;
    let max = entry.max_offset();
    if delta < 0
        && after == 0
        && (before > 0 || region.mode == ScrollMode::VirtualizedTail)
        && let Some(target) = &region.on_near_start
    {
        return dispatch_target(target.clone());
    }
    if delta > 0
        && after >= max
        && max > 0
        && let Some(target) = &region.on_near_end
    {
        return dispatch_target(target.clone());
    }
    if before != after {
        EventOutcome::Redraw
    } else {
        EventOutcome::None
    }
}

fn dismiss_top_overlay(state: &mut TuiState) -> EventOutcome {
    for region in state.hit_regions.iter().rev() {
        if let HitAction::DismissOverlay(id, target) = &region.action {
            return dismiss(id.clone(), target.clone());
        }
    }
    EventOutcome::None
}

fn dismiss(id: String, target: Option<UiActionTarget>) -> EventOutcome {
    let Some(target) = target else {
        return EventOutcome::None;
    };
    let mut outcome = dispatch_target(target);
    if let EventOutcome::Dispatch(req) = &mut outcome {
        req.surface_id = id;
    }
    outcome
}

fn binding_spec(field_id: &str, binding: &ComposerBinding) -> ActionSpec {
    ActionSpec {
        surface_id: field_id.to_owned(),
        service: binding.target.service.clone(),
        plugin_id: binding.target.plugin_id.clone(),
        action_id: binding.target.action_id.clone(),
        payload: binding.target.payload.clone(),
        field_ids: vec![field_id.to_owned()],
    }
}

fn dispatch_spec(state: &mut TuiState, spec: &ActionSpec, clear_inputs: bool) -> EventOutcome {
    let fields = state.collect_fields(&spec.field_ids);
    let req = spec.into_request(fields);
    if clear_inputs {
        for id in &spec.field_ids {
            let composer = state.hit_regions.iter().any(|r| {
                matches!(&r.action, HitAction::FocusInput { field_id, multiline: true, .. } if field_id == id)
            });
            if composer && let Some(buf) = state.inputs.get_mut(id) {
                buf.clear();
            }
        }
    }
    EventOutcome::Dispatch(req)
}

fn dispatch_target(target: UiActionTarget) -> EventOutcome {
    EventOutcome::Dispatch(UiActionReq {
        surface_id: target.action_id.clone(),
        plugin_id: target.plugin_id,
        service: target.service,
        action_id: target.action_id,
        payload: target.payload,
    })
}
