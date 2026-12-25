use std::collections::BTreeMap;
use std::time::Instant;

use nacho_contracts::ui::{
    Axis, ComposerBinding, DropdownAction, DropdownItem, DropdownSidePanel, MenuPlacement,
    ScrollMode, UiActionReq, UiActionTarget,
};
use ratatui::layout::Rect;
use serde_json::Value;

use crate::input::InputBuffer;

#[derive(Debug, Clone)]
pub struct ActionSpec {
    pub surface_id: String,
    pub service: String,
    pub plugin_id: String,
    pub action_id: String,
    pub payload: Value,
    pub field_ids: Vec<String>,
}

impl ActionSpec {
    pub fn into_request(&self, fields: Value) -> UiActionReq {
        let payload = merge_fields(self.payload.clone(), fields);
        UiActionReq {
            surface_id: self.surface_id.clone(),
            plugin_id: self.plugin_id.clone(),
            service: self.service.clone(),
            action_id: self.action_id.clone(),
            payload,
        }
    }
}

fn merge_fields(mut base: Value, fields: Value) -> Value {
    let Some(map) = fields.as_object() else {
        return base;
    };
    if map.is_empty() {
        return base;
    }
    match &mut base {
        Value::Object(obj) => {
            obj.insert("fields".to_owned(), fields);
            base
        }
        _ => serde_json::json!({ "fields": fields }),
    }
}

#[derive(Debug, Clone)]
pub enum HitAction {
    Dispatch(ActionSpec),
    Submit(ActionSpec),
    FocusInput {
        field_id: String,
        submit: Option<ActionSpec>,
        bindings: Vec<ComposerBinding>,
        multiline: bool,
    },
    ToggleCollapsible(String),
    OpenDropdown(Box<DropdownPopupSpec>),
    SelectDropdownItem {
        in_side_panel: bool,
        index: usize,
    },
    TriggerDropdownAction(Box<DropdownAction>),
    DismissOverlay(String, Option<UiActionTarget>),
    DragWidth(Box<WidthDrag>),
    DragSplit {
        id: String,
        axis: Axis,
        area: Rect,
    },
    CloseDropdown,
}

#[derive(Debug, Clone)]
pub struct DropdownPopupSpec {
    pub id: String,
    pub anchor: Rect,
    pub placement: MenuPlacement,
    pub items: Vec<DropdownItem>,
    pub side_panel: Option<DropdownSidePanel>,
    pub header_action: Option<DropdownAction>,
    pub rail_actions: Vec<DropdownAction>,
    pub on_open_action: Option<DropdownAction>,
}

#[derive(Debug, Clone)]
pub struct DropdownPopupState {
    pub spec: DropdownPopupSpec,
    pub selected: usize,
    pub side_selected: usize,
    pub side_focused: bool,
}

#[derive(Debug, Clone)]
pub struct HitRegion {
    pub id: String,
    pub rect: Rect,
    pub action: HitAction,
    pub focusable: bool,
}

#[derive(Debug, Clone)]
pub struct ScrollRegion {
    pub id: String,
    pub rect: Rect,
    pub mode: ScrollMode,
    pub on_near_start: Option<UiActionTarget>,
    pub on_near_end: Option<UiActionTarget>,
}

#[derive(Debug, Clone, Default)]
pub struct ScrollState {
    pub offset: u16,
    pub content_height: u16,
    pub viewport_height: u16,
    pub pinned_tail: bool,
}

impl ScrollState {
    pub fn max_offset(&self) -> u16 {
        self.content_height.saturating_sub(self.viewport_height)
    }

    pub fn clamp(&mut self, mode: ScrollMode) {
        let max = self.max_offset();
        if mode == ScrollMode::VirtualizedTail && self.pinned_tail {
            self.offset = max;
        } else {
            self.offset = self.offset.min(max);
        }
    }

    pub fn scroll_by(&mut self, delta: i32, mode: ScrollMode) {
        let max = self.max_offset();
        let next = if delta < 0 {
            self.offset.saturating_sub(delta.unsigned_abs() as u16)
        } else {
            self.offset.saturating_add(delta as u16).min(max)
        };
        self.offset = next;
        if mode == ScrollMode::VirtualizedTail {
            self.pinned_tail = next >= max;
        }
    }
}

#[derive(Debug, Clone)]
pub struct WidthDrag {
    pub id: String,
    pub start: u16,
    pub width: u16,
    pub x: u16,
    pub limits: (u16, u16),
    pub target: UiActionTarget,
}

#[derive(Debug, Clone)]
pub struct DragSplitState {
    pub id: String,
    pub axis: Axis,
    pub area: Rect,
}

#[derive(Debug, Default)]
pub struct TuiState {
    pub(crate) pending: crate::pending::Pending,
    pub forms: nacho_contracts::ui::Forms,
    pub focused_id: Option<String>,
    pub change_actions: BTreeMap<String, ActionSpec>,
    pub inputs: BTreeMap<String, InputBuffer>,
    pub scrolls: BTreeMap<String, ScrollState>,
    pub collapsibles: BTreeMap<String, bool>,
    pub split_ratios: BTreeMap<String, u16>,
    pub open_dropdown: Option<DropdownPopupState>,
    pub dragging_split: Option<DragSplitState>,
    pub dragging_width: Option<Box<WidthDrag>>,
    pub pending_width: Option<(String, u16)>,
    pub hit_regions: Vec<HitRegion>,
    pub scroll_regions: Vec<ScrollRegion>,
    pub cursor_pos: Option<(u16, u16)>,
    pub spinner_frame: usize,
    pub toast: Option<(String, Instant)>,
    pub has_overlay: bool,
    pub quit_requested: bool,
}

impl TuiState {
    pub fn begin_frame(&mut self) {
        self.hit_regions.clear();
        self.change_actions.clear();
        self.scroll_regions.clear();
        self.cursor_pos = None;
        self.has_overlay = false;
        if let Some((_, expires)) = &self.toast
            && Instant::now() >= *expires
        {
            self.toast = None;
        }
    }

    pub fn set_toast(&mut self, message: impl Into<String>) {
        self.toast = Some((message.into(), Instant::now() + std::time::Duration::from_secs(4)));
    }

    pub fn ensure_input(&mut self, field_id: &str, initial: &str) -> &mut InputBuffer {
        let entry = self
            .inputs
            .entry(field_id.to_owned())
            .or_insert_with(|| InputBuffer::from_initial(initial));
        entry.sync_external(initial);
        entry
    }

    pub fn input_text(&self, field_id: &str) -> String {
        self.inputs
            .get(field_id)
            .map(|buf| buf.text().to_owned())
            .unwrap_or_default()
    }

    pub fn collect_fields(&self, field_ids: &[String]) -> Value {
        let mut map = serde_json::Map::new();
        for id in field_ids {
            map.insert(id.clone(), Value::String(self.input_text(id)));
        }
        Value::Object(map)
    }

    pub fn is_collapsible_open(&self, id: &str, default_open: bool) -> bool {
        self.collapsibles.get(id).copied().unwrap_or(default_open)
    }

    pub fn toggle_collapsible(&mut self, id: &str, default_open: bool) {
        let next = !self.is_collapsible_open(id, default_open);
        self.collapsibles.insert(id.to_owned(), next);
    }

    pub fn split_ratio(&self, id: &str, initial_pct: u8) -> u16 {
        self.split_ratios
            .get(id)
            .copied()
            .unwrap_or_else(|| u16::from(initial_pct.clamp(10, 90)))
    }

    pub fn ensure_focus(&mut self) {
        if let Some(current) = &self.focused_id
            && self
                .hit_regions
                .iter()
                .any(|region| region.focusable && &region.id == current)
        {
            return;
        }
        let composer = self.hit_regions.iter().find(|region| {
            region.focusable
                && matches!(
                    region.action,
                    HitAction::FocusInput {
                        multiline: true,
                        ..
                    }
                )
        });
        if let Some(region) = composer {
            self.focused_id = Some(region.id.clone());
            return;
        }
        self.focused_id = self
            .hit_regions
            .iter()
            .find(|region| region.focusable)
            .map(|region| region.id.clone());
    }

    pub fn focused_region(&self) -> Option<&HitRegion> {
        let id = self.focused_id.as_deref()?;
        self.hit_regions
            .iter()
            .rev()
            .find(|region| region.focusable && region.id == id)
    }

    pub fn is_input_focused(&self) -> bool {
        matches!(
            self.focused_region().map(|region| &region.action),
            Some(HitAction::FocusInput { .. })
        )
    }

    pub fn cycle_focus(&mut self, backwards: bool) {
        let ids: Vec<String> = self
            .hit_regions
            .iter()
            .filter(|region| region.focusable)
            .map(|region| region.id.clone())
            .collect();
        if ids.is_empty() {
            self.focused_id = None;
            return;
        }
        let current = self
            .focused_id
            .as_deref()
            .and_then(|id| ids.iter().position(|item| item == id));
        let next_idx = match (current, backwards) {
            (Some(idx), false) => (idx + 1) % ids.len(),
            (Some(0), true) => ids.len() - 1,
            (Some(idx), true) => idx - 1,
            (None, false) => 0,
            (None, true) => ids.len() - 1,
        };
        self.focused_id = Some(ids[next_idx].clone());
    }

    pub fn hit_test(&self, col: u16, row: u16) -> Option<&HitRegion> {
        self.hit_regions
            .iter()
            .rev()
            .find(|region| contains(region.rect, col, row))
    }

    pub fn scroll_at(&self, col: u16, row: u16) -> Option<&ScrollRegion> {
        self.scroll_regions
            .iter()
            .rev()
            .find(|region| contains(region.rect, col, row))
    }
}

pub fn contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x
        && col < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}
