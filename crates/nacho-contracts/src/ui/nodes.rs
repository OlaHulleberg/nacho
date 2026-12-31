use serde::{Deserialize, Serialize};

use super::canvas::CanvasShape;
use super::style::*;
use super::suggest::SuggestGroup;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrollMode {
    #[default]
    Standard,
    VirtualizedTop,
    VirtualizedTail,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiActionTarget {
    pub service: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub plugin_id: String,
    pub action_id: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComposerBinding {
    pub chord: String,
    pub target: UiActionTarget,
    pub label: String,
}

fn default_split_ratio() -> u8 {
    50
}


#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiNode {
    Box {
        #[serde(default)]
        style: NodeStyle,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Clickable {
        id: String,
        #[serde(default)]
        style: NodeStyle,
        #[serde(default, skip_serializing_if = "is_false")]
        active: bool,
        #[serde(default)]
        service: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        plugin_id: String,
        action_id: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        payload: serde_json::Value,
        #[serde(default)]
        children: Vec<UiNode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        context_menu: Vec<DropdownItem>,
    },
    Scroll {
        id: String,
        #[serde(default)]
        style: NodeStyle,
        #[serde(default, skip_serializing_if = "is_default")]
        mode: ScrollMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_near_start: Option<UiActionTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_near_end: Option<UiActionTarget>,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Overlay {
        id: String,
        #[serde(default, skip_serializing_if = "is_false")]
        dim_backdrop: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dismiss: Option<UiActionTarget>,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    SplitPane {
        id: String,
        #[serde(default)]
        axis: Axis,
        #[serde(default = "default_split_ratio")]
        initial_ratio_pct: u8,
        #[serde(default)]
        min_first_px: u16,
        #[serde(default)]
        min_second_px: u16,
        first: Box<UiNode>,
        second: Box<UiNode>,
    },
    Spacer,
    Column {
        #[serde(default)]
        gap: u16,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Row {
        #[serde(default)]
        gap: u16,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Grid {
        columns: u8,
        #[serde(default)]
        gap: u16,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Spinner {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u16>,
    },
    Dropdown {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search_placeholder: Option<String>,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        avatar: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_tone: Option<UiTone>,
        #[serde(default, skip_serializing_if = "is_default")]
        variant: ButtonVariant,
        #[serde(default, skip_serializing_if = "is_default")]
        trigger_style: DropdownTriggerStyle,
        #[serde(default, skip_serializing_if = "is_default")]
        placement: MenuPlacement,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        menu_animation: Option<AnimationSpec>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        items: Vec<DropdownItem>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        side_panel: Option<DropdownSidePanel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        header_action: Option<DropdownAction>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        rail_actions: Vec<DropdownAction>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_open_action: Option<DropdownAction>,
    },
    Card {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Text {
        value: String,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
        #[serde(default, skip_serializing_if = "is_false")]
        bold: bool,
    },
    SelectableText {
        id: String,
        value: String,
        #[serde(default, skip_serializing_if = "is_default")]
        size: TextSize,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
    },
    RichText {
        value: String,
        #[serde(default, skip_serializing_if = "is_default")]
        size: TextSize,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
        #[serde(default, skip_serializing_if = "is_false")]
        bold: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        mono: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        truncate: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size_px: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weight: Option<FontWeightSpec>,
    },
    Markdown {
        id: String,
        content: String,
        #[serde(default, skip_serializing_if = "is_false")]
        stream_smooth: bool,
    },
    Icon {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u16>,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    Image {
        id: String,
        source: ImageSourceSpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        radius: Option<u16>,
        #[serde(default, skip_serializing_if = "is_default")]
        fit: ImageFit,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alt: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        lightbox: bool,
    },
    Avatar {
        asset: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rounded: Option<u16>,
    },
    StatusDot {
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        size: Option<u16>,
    },
    Code {
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    DiffView {
        path: String,
        #[serde(default)]
        additions: u32,
        #[serde(default)]
        deletions: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        lines: Vec<DiffLine>,
    },
    Badge {
        label: String,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
    },
    ActionButton {
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        hold_menu: Vec<DropdownItem>,
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tooltip: Option<String>,
        #[serde(default, skip_serializing_if = "is_default")]
        variant: ButtonVariant,
        #[serde(default)]
        service: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        plugin_id: String,
        action_id: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        payload: serde_json::Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        field_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        disabled: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        loading: bool,
    },
    ListItem {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        badge: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        active: bool,
        #[serde(default)]
        service: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        plugin_id: String,
        action_id: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        payload: serde_json::Value,
    },
    ToggleSwitch {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        checked: bool,
        #[serde(default)]
        service: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        plugin_id: String,
        action_id: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        payload: serde_json::Value,
    },
    Collapsible {
        id: String,
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subtitle: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trailing: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
        #[serde(default, skip_serializing_if = "is_false")]
        default_open: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        live: bool,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    TextArea {
        field_id: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        value: String,
    },
    TextInput {
        field_id: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        value: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        icon: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        shortcut_hint: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        masked: bool,
        #[serde(default)]
        service: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        plugin_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        submit_action: Option<String>,
    },
    Composer {
        field_id: String,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        service: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        plugin_id: String,
        action_id: String,
        #[serde(default, skip_serializing_if = "is_false")]
        supports_attachments: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        supports_audio: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dictation: Option<Box<crate::voice::Dictation>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attachment_scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attachment_hint: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bottom_left: Vec<UiNode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        bottom_right: Vec<UiNode>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        suggest: Vec<SuggestGroup>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        submit_bindings: Option<Vec<ComposerBinding>>,
    },
    ImageGallery {
        id: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<crate::llm::ImageAttachment>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thumb_size: Option<u16>,
    },
    KeyValue {
        key: String,
        value: String,
    },
    Progress {
        value: u32,
        max: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "is_default")]
        tone: UiTone,
        #[serde(default, skip_serializing_if = "is_false")]
        compact: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        marker: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color: Option<String>,
    },
    Canvas {
        id: String,
        width: u16,
        height: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<String>,
        #[serde(default)]
        shapes: Vec<CanvasShape>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        on_click: Option<UiActionTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alt: Option<String>,
    },
    WindowControls,
    Divider,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ThemePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_bg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_bubble: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub border: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub danger: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LayoutPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_system_titlebar: Option<bool>,
}
